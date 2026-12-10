// std/od_calibration.rhai -- the OD calibration of an experiment, as a script
// (replaces the legacy `CalibrateOD` action).
//
// The user fills the vial with a medium of known OD (`true_od`, 0 for a
// blank), sets the thermostat to the culture temperature, and activates this
// script. It
//   1. waits until `thermostat.thermalized` is true (it reads no
//      temperatures itself; the thermostat must be active, else the wait
//      does not finish and the user cancels by deactivating the script),
//   2. measures like `cycle` does (stirrer off for 5 s, then 4 laser
//      readings) every `interval_s`, the stirrer on at
//      `stir_level` in between,
//   3. decides by itself when the readings have settled (below), computes
//      the `zero` (the raw reading that maps to `true_od` by the legacy
//      formula, inverse below), keeps it in `persist` and publishes it,
//   4. writes `record(#{zero, raw, true_od})`, emits `settled` and
//      deactivates itself (the stirrer goes to its safe value).
// There is no timeout: it runs until it has settled or the user deactivates
// it (a cancel; the previous zero and `calibrated` stay).
//
// Owns:    stir
// Exports: zero          raw laser reading of the blank (legacy OD0), 0 .. 100000
//          calibrated    true once a zero has been accepted in this experiment
//          calibrated_at experiment time (s, `now()`, like the other time values) of the
//                        last accepted calibration; -1 while not calibrated
//          status        "idle" | "waiting_temperature" | "measuring"  (not persisted; idle again once the
//                        script has settled and deactivated: the result is `calibrated`)
//          readings      readings taken since the temperature settled (not persisted)
//          mean          mean raw reading of the window (not persisted)
//          std_error     standard error of that mean (not persisted)
//          slope         drift of the raw reading in counts/min (not persisted)
//          message       what the script is waiting for (not persisted)
//          `zero`, `calibrated` and `calibrated_at` are persisted: the calibration lives for the
//          experiment (it survives restarts and deactivation), a new experiment
//          starts uncalibrated. `cycle` refuses to be activated before.
// Options: true_od      OD of the medium in the vial (default 0)
//          rel_tol      relative tolerance of the settling test (default 0.003)
//          n_min        window size: the readings that must agree (default 10)
//          interval_s   time between two measurements (default 30 s)
//          stir_level   stirrer level while waiting and between readings (default 0.5)
// Events:  od_calibration.settled   (no data; the result is in the record)
//
// Settling test (`window_stats`, `settle_test`; pure functions). The window is
// the last `n_min` raw readings (each the mean of 4 laser readings). The
// readings have settled when the window is full and
//   * standard error of the mean  se = sd / sqrt(n_min)   <=  rel_tol * mean, and
//   * drift over the window  |slope| * (t_last - t_first)  <=  rel_tol * mean,
// where slope is the least-squares slope of the readings against time. The
// zero is calculated from the window's mean.
// Why a window and no exponentially weighted mean: the standard error of an
// EW mean does not shrink as readings are added (its effective sample size
// is (2 - alpha) / alpha whatever n), so "the error is small enough" would
// either hold from the start or never; the window's standard error shrinks
// with the window size, which the user can set (`n_min`). If the noise is so
// large that sd / sqrt(n_min) > rel_tol * mean, the message says so (raise
// `rel_tol` or `n_min`); the script keeps measuring, as for any condition.
//
// OD formula (legacy, laser): r = log10(zero / raw), od = b r + a r^2 with
// `hw.od.cal_b` = b and `hw.od.cal_a` = a; inverse: r = sqrt(od / a + (b / 2a)^2)
// - b / 2a and zero = raw * 10^r. A zero outside 0 .. 100000 (legacy limits)
// is not accepted: the script keeps measuring and warns once (`log_warn`)
// when the condition starts.

describe(#{ title: "OD calibration", standard: true,
            description: "Measures the OD zero with a medium of known OD in the vial. The cycle cannot be switched on before this has been done." });
own(["stir"]);

export("zero", #{ min: 0.0, max: 100000.0, default: 0.0, label: "Zero (raw reading)", group: "Result",
                  precision: 0, description: "raw laser reading of the blank (legacy OD0)" });
export("calibrated", #{ default: false, label: "Calibrated", group: "Result",
                        description: "a zero has been accepted in this experiment" });
export("calibrated_at", #{ unit: "s", default: -1.0, label: "Calibrated at", group: "Result", precision: 0,
                           description: "experiment time (s) of the last accepted calibration; -1: not calibrated" });
export("status", #{ default: "idle", persist: false, label: "Status", group: "Progress",
                    choices: ["idle", "waiting_temperature", "measuring"],
                    description: "idle | waiting_temperature | measuring (a finished calibration shows in calibrated and calibrated_at)" });
export("readings", #{ default: 0, persist: false, label: "Readings", group: "Progress",
                      description: "readings taken since the temperature settled" });
export("mean", #{ default: 0.0, persist: false, label: "Mean reading", group: "Progress", precision: 0,
                  description: "mean raw reading of the window" });
export("std_error", #{ default: 0.0, persist: false, label: "Standard error", group: "Progress", precision: 1,
                       description: "standard error of that mean" });
export("slope", #{ unit: "counts/min", default: 0.0, persist: false, label: "Drift", group: "Progress", precision: 1,
                   description: "drift of the raw reading" });
export("message", #{ default: "", persist: false, label: "Message", group: "Progress" });

option("true_od", #{ unit: "OD", min: 0.0, max: 10.0, default: 0.0, label: "OD of the medium", group: "Calibration",
                     step: 0.01, precision: 3, description: "OD of the medium in the vial" });
option("rel_tol", #{ min: 0.00001, max: 0.5, default: 0.003, label: "Settling tolerance", group: "Settling",
                     advanced: true, description: "relative tolerance of the settling test" });
option("n_min", #{ min: 3, max: 200, default: 10, label: "Readings that must agree", group: "Settling",
                   advanced: true, description: "readings that must agree (window size)" });
option("interval_s", #{ unit: "s", min: 6.0, max: 3600.0, default: 30.0, label: "Measurement interval", group: "Settling",
                        advanced: true, description: "time between measurements" });
option("stir_level", #{ min: 0.0, max: 1.0, default: 0.5, label: "Stirring level", group: "Settling",
                        step: 0.1, advanced: true, description: "stirrer level while waiting and between readings" });

const TICK_S = 5.0;
const SETTLE_S = 5.0;           // stirrer off before a measurement (as in cycle)
const MEASURE_MAX_S = 60.0;     // a measurement that takes longer is lost
const READINGS = 4;             // laser readings per measurement (legacy)
const ZERO_MIN = 0.0;
const ZERO_MAX = 100000.0;
const LN10 = 2.302585092994046;
on(every(TICK_S), "handle_tick");

persist.zero = 0.0;
persist.calibrated = false;
state.phase = "";               // "" | "waiting" | "measuring"
state.busy = false;             // a measurement is under way (the stirrer is off)
state.measuring = false;        // the laser readings have been started
state.sample_start = 0.0;
state.next_t = 0.0;
state.count = 0;                // readings taken since the temperature settled
state.raws = [];
state.times = [];
state.zero_bad = false;         // the out-of-range warning was given

// ---- pure functions -------------------------------------------------------

// i: #{ raw, zero, a, b } -> the OD of a raw reading (the legacy formula; the
// same as `cycle`'s).
fn od_from_raw(i) {
    if i.raw.abs() <= 0.001 || i.zero <= 0.0 { return 0.0; }
    let r = (i.zero / i.raw).ln() / LN10;
    i.b * r + i.a * r * r
}

// i: #{ raw, true_od, a, b } -> the zero for which `raw` reads as `true_od`
// (the inverse of the above); () if the curve has no solution (a <= 0, b <= 0).
fn zero_from_raw(i) {
    let od = i.true_od;
    if od < 0.0 { od = 0.0; }
    let r = 0.0;
    if i.a > 1.0e-12 {
        let h = i.b / (2.0 * i.a);
        r = (od / i.a + h * h).sqrt() - h;
    } else if i.b > 0.0 {
        r = od / i.b;
    } else {
        return ();
    }
    i.raw * 10.0 ** r
}

// i: #{ xs: raw readings, ts: their times (s) } -> #{ n, mean, sd, se, slope, span }
// slope in counts/s (least squares against time), span = last time - first.
fn window_stats(i) {
    let xs = i.xs;
    let ts = i.ts;
    let n = xs.len();
    if n == 0 { return #{ n: 0, mean: 0.0, sd: 0.0, se: 0.0, slope: 0.0, span: 0.0 }; }
    let sum = 0.0;
    let tsum = 0.0;
    for k in 0..n { sum += xs[k]; tsum += ts[k]; }
    let mean = sum / n;
    let tmean = tsum / n;
    let sxx = 0.0;
    let sxy = 0.0;
    let ss = 0.0;
    for k in 0..n {
        let dx = xs[k] - mean;
        let dt = ts[k] - tmean;
        ss += dx * dx;
        sxx += dt * dt;
        sxy += dt * dx;
    }
    let sd = 0.0;
    if n > 1 { sd = (ss / (n - 1)).sqrt(); }
    let slope = 0.0;
    if sxx > 0.0 { slope = sxy / sxx; }
    #{ n: n, mean: mean, sd: sd, se: sd / (n * 1.0).sqrt(), slope: slope, span: ts[n - 1] - ts[0] }
}

// i: #{ st: window_stats, n_min, rel_tol } -> #{ settled, why }
fn settle_test(i) {
    let st = i.st;
    let n_min = i.n_min;
    let rel_tol = i.rel_tol;
    if st.n < n_min {
        return #{ settled: false, why: "collecting readings: " + st.n + " of " + n_min };
    }
    if st.mean <= 0.0 {
        return #{ settled: false, why: "no light reaches the sensor (mean reading " + st.mean + ")" };
    }
    let tol = rel_tol * st.mean;
    if st.se > tol {
        return #{ settled: false, why: "readings too noisy: standard error " + pct(st.se / st.mean)
                  + " of the mean, tolerance " + pct(rel_tol) + " (raise rel_tol or n_min)" };
    }
    let drift = st.slope.abs() * st.span;
    if drift > tol {
        return #{ settled: false, why: "readings still drifting: " + pct(drift / st.mean)
                  + " over the window, tolerance " + pct(rel_tol) };
    }
    #{ settled: true, why: "settled" }
}

fn pct(x) { "" + ((x * 10000.0).round() / 100.0) + " %" }

// ---- handlers ---------------------------------------------------------------

fn enter_waiting() {
    state.phase = "waiting";
    state.busy = false;
    state.measuring = false;
    state.count = 0;
    state.raws = [];
    state.times = [];
    od_calibration.readings = 0;
    od_calibration.mean = 0.0;
    od_calibration.std_error = 0.0;
    od_calibration.slope = 0.0;
    od_calibration.status = "waiting_temperature";
    od_calibration.message = "waiting for the temperature (thermostat.thermalized)";
    hw.stir.level = od_calibration.stir_level;
}

fn handle_tick(info) {
    if state.busy {
        if now() < state.sample_start + SETTLE_S + MEASURE_MAX_S { return; }
        // The reading never came (e.g. the reactor process was restarted): again.
        log_warn("od_calibration: a measurement was lost");
        end_sample();
    }
    if !thermostat.thermalized {
        if state.phase != "waiting" { enter_waiting(); }
        return;
    }
    if state.phase != "measuring" {
        state.phase = "measuring";
        state.next_t = 0.0;
        od_calibration.status = "measuring";
        od_calibration.message = "collecting readings: 0 of " + od_calibration.n_min;
    }
    // Half a tick of slack (as in `cycle`): a tick that runs a few ms earlier
    // on the 5 s grid than the one that started the previous measurement
    // would otherwise wait a whole extra tick (interval 30 s -> 35 s).
    if now() < state.next_t - TICK_S / 2.0 { return; }
    state.busy = true;
    state.sample_start = now();
    hw.stir.level = 0.0;
    on(after(SETTLE_S), "handle_sample");
}

fn handle_sample(info) {
    // Not a leftover of a sample that was given up.
    if !state.busy || now() < state.sample_start + SETTLE_S - 0.05 { return; }
    if !thermostat.thermalized {      // the temperature left the tolerance: start over
        enter_waiting();
        return;
    }
    state.measuring = true;
    measure(#{ od: READINGS }, "handle_measured");
}

// The sample is over: stirrer on, the next one is due an interval after its start.
fn end_sample() {
    state.busy = false;
    state.measuring = false;
    hw.stir.level = od_calibration.stir_level;
    state.next_t = state.sample_start + od_calibration.interval_s;
}

fn handle_measured(info, result) {
    if !state.measuring { return; }   // the result of a sample that was given up
    end_sample();
    if info.error != () {
        log_error("od_calibration: measurement failed: " + info.error);
        return;
    }
    let sum = 0.0;
    for r in result.od { sum += r; }
    let raw = sum / READINGS;
    let n_min = od_calibration.n_min;
    state.raws.push(raw);
    state.times.push(now());
    state.count += 1;
    while state.raws.len() > n_min { state.raws.remove(0); state.times.remove(0); }

    let st = window_stats(#{ xs: state.raws, ts: state.times });
    od_calibration.readings = state.count;
    od_calibration.mean = st.mean;
    od_calibration.std_error = st.se;
    od_calibration.slope = st.slope * 60.0;
    let v = settle_test(#{ st: st, n_min: n_min, rel_tol: od_calibration.rel_tol });
    if !v.settled {
        od_calibration.message = v.why;
        return;
    }

    let true_od = od_calibration.true_od;
    let zero = zero_from_raw(#{ raw: st.mean, true_od: true_od, a: hw.od.cal_a, b: hw.od.cal_b });
    if zero == () || zero <= ZERO_MIN || zero > ZERO_MAX {
        let why = "the zero for OD " + true_od + " would be " + zero
                  + ", outside 0 .. 100000: check the medium, the optics and the true OD";
        od_calibration.message = why;
        if !state.zero_bad {
            log_warn("od_calibration: " + why);
            state.zero_bad = true;
        }
        return;
    }
    persist.zero = zero;
    persist.calibrated = true;
    od_calibration.zero = zero;
    od_calibration.calibrated = true;
    od_calibration.calibrated_at = now();
    record(#{ zero: zero, raw: st.mean, true_od: true_od });
    emit("settled");
    deactivate();
}
