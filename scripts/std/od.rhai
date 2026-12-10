// std/od.rhai: measures the OD.
//
// It must be calibrated first: with a known OD in the vial, usually the medium
// before the inoculation, enter that OD and press Calibrate. Once the temperature
// is right, it collects raw readings until they have settled. Switching the script
// off cancels a calibration; the last one then stays.

describe(#{ title: "OD", standard: true,
            description: "Measures the OD whenever the culture has settled. Calibrate it first." });
needs(["chemostat", "thermostat"]);
export("true_od",   #{ direction: "input", default: 0.0, min: 0.0, max: 10.0, unit: "OD", label: "True OD in the vial", group: "Calibration", precision: 3,
                       description: "used by the calibration only" });
export("calibrate",  #{ type: "event", label: "Calibrate", group: "Calibration",
                        description: "takes 20 minutes or more; set the true OD first" });
export("tolerance", #{ direction: "input", default: 0.01, min: 0.0001, max: 1.0, unit: "OD", label: "Settling tolerance", group: "Calibration", precision: 4, advanced: true });
export("window",    #{ direction: "input", default: 20, min: 3, max: 200, label: "Readings that must agree", group: "Calibration", advanced: true });
export("value",      #{ default: 0.0, unit: "OD", record: true, label: "OD", group: "OD", plot: "OD", overview: true, precision: 3 });
export("calibrated", #{ default: false, label: "Calibrated", group: "Calibration" });
export("zero",       #{ default: 0.0, label: "Zero (raw reading at OD 0)", group: "Calibration", precision: 0 });
export("status",     #{ default: "", persist: false, label: "OD status", group: "OD", overview: true });
export("readings",   #{ default: 0, persist: false, label: "Readings", group: "Calibration" });
export("error",      #{ default: 0.0, persist: false, unit: "OD", label: "Error", group: "Calibration", precision: 4 });
export("drift",      #{ default: 0.0, persist: false, unit: "OD", label: "Drift", group: "Calibration", precision: 4 });

// The OD curve: OD = CAL_B r + CAL_A r^2, r = log10(zero / raw).
const CAL_A = 0.226;                    // legacy LASERa
const CAL_B = 1.833;                    // legacy LASERb
const ZERO_MAX = 100000.0;              // as in legacy
const LN10 = 2.302585092994046;

on(event("od.calibrate"), "handle_calibrate");
on(event("chemostat.settled"), "handle_settled");

state.calibrating = false;
state.raws = [];                         // the last raw readings of the calibration
state.times = [];

fn handle_calibrate(info) {
    state.calibrating = true;
    od.calibrated = false;
    restart();
    od.status = "calibration: starting";
}

fn restart() {
    state.raws = [];
    state.times = [];
    od.readings = 0;
}

fn handle_settled(info) {
    if !state.calibrating {
        od.calibrated = od.zero > 0.0;
        if !od.calibrated {
            od.status = "not calibrated: set the true OD and press Calibrate";
            return;
        }
    } else if !thermostat.thermalized {
        restart();
        od.status = "calibration: waiting for the temperature (is the thermostat on?)";
        return;
    }
    hold("chemostat.settled", 10.0);
    measure(#{ od: 4 }, "handle_readings");
}

fn handle_readings(info, result) {
    release("chemostat.settled");
    if result.od == () {
        log_error(`OD measurement failed: ${info.error}`);
        return;
    }
    record(#{ raw: mean(result.od) });
    if state.calibrating {
        calibrate(result.od);
    } else {
        od.status = "measuring";
        od.value = od_of(result.od, od.zero);
    }
}

// One more reading for the calibration, which ends once they have settled.
fn calibrate(readings) {
    state.raws.push(mean(readings));
    state.times.push(now());
    while state.raws.len() > od.window { state.raws.remove(0); state.times.remove(0); }
    od.readings = state.raws.len();
    if state.raws.len() < od.window {
        od.status = `calibration: ${state.raws.len()} of ${od.window} readings`;
        return;
    }
    let raw = mean(state.raws);
    if raw <= 1.0 {
        od.status = "calibration: no light reaches the sensor";
        return;
    }

    // The error of the mean, and the drift over the window, as ODs.
    let zero = zero_of(raw, od.true_od);
    let values = [];
    for x in state.raws { values.push(od_of([x], zero)); }
    let fit = fit_line(state.times, values);
    od.error = fit.error;
    od.drift = fit.drift;
    if fit.error > od.tolerance {
        od.status = "calibration: the readings are too noisy";
    } else if fit.drift.abs() > od.tolerance {
        od.status = "calibration: the readings are still drifting";
    } else if zero > ZERO_MAX {
        od.status = "calibration: too much light; check the medium and its OD";
    } else {
        od.zero = zero;
        od.calibrated = true;
        state.calibrating = false;
        od.status = "calibrated";
        record(#{ zero: zero, true_od: od.true_od });
    }
}

// The legacy OD formula, the mean over the raw readings.
fn od_of(readings, zero) {
    let sum = 0.0;
    for raw in readings {
        if raw > 0.001 {
            let r = (zero / raw).ln() / LN10;
            sum += CAL_B * r + CAL_A * r * r;
        }
    }
    sum / readings.len()
}

// Its inverse: the zero for which `raw` reads as the OD `value`.
fn zero_of(raw, value) {
    let h = CAL_B / (2.0 * CAL_A);
    raw * 10.0 ** ((value / CAL_A + h * h).sqrt() - h)
}

fn mean(xs) {
    let sum = 0.0;
    for x in xs { sum += x; }
    sum / xs.len()
}

// The standard error of the mean of `xs`, and their drift over the times `ts`:
// the slope of the fitted line times the time span.
fn fit_line(ts, xs) {
    let n = xs.len();
    let x0 = mean(xs);
    let t0 = mean(ts);
    let sxx = 0.0;
    let stt = 0.0;
    let stx = 0.0;
    for k in 0..n {
        let x = xs[k] - x0;
        let t = ts[k] - t0;
        sxx += x * x;
        stt += t * t;
        stx += t * x;
    }
    #{ error: (sxx / (n - 1) / n).sqrt(), drift: stx / stt * (ts[n - 1] - ts[0]) }
}
