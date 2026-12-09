// std/thermostat.rhai -- heater control (port of legacy `Thermostat()`).
//
// PI controller + a model-predictive feed-forward term for the cooling effect
// of incoming media, run every 30 s.
//
// Owns:      heater
// Exports:   thermostat.target   (writable, record, role temperature_setpoint)
//              culture temperature set-point in deg C. Default 37 (legacy);
//              the runtime clamps it to the HAL safety cap (35 deg C in the
//              test profile), so on a test-profile device the default is 35.
//            thermostat.enabled  (writable, bool, default true)
//              false: heater off (legacy `Thermostat.ON == 0`).
//            thermostat.duty     (record) the heater duty last commanded.
//            thermostat.ir_faults (record) consecutive control runs without a
//              usable IR reading (0 = sensor fine).
//            thermostat.thermalized (read-only, not persisted) true once the
//              smoothed IR temperature has been within `thermalized_tol` of
//              the target for `thermalized_hold_s` (see below);
//              `od_calibration` waits for it.
// Options:   thermalized_tol (deg C, default 0.5), thermalized_hold_s (s,
//              default 300).
// Reads:     temp.external, pump1.rate (the MPC term; written by `cycle`).
// Memory:    persist: integral, last_target.
//            state (reset at a deactivation): last_good_ir, last_good_t, faults,
//              ir_smooth, in_since.
//
// Behaviour (legacy constants):
//   e = target - IR; |e| < 2: P = 0.25 e, I += 0.0005 * 30 * e;  else P = 0.5 e
//   I reset to 0 on a set-point jump > 2 deg C (and on the first run, because
//   last_target starts at -1 as in legacy), else clamped to [0, 1]
//   MPC = 2.5 * (IR - external) * pump1.rate   (only when external > 0)
//   duty = clamp(P + I + MPC, 0, 1)
//
// Settling time: the legacy gains are slow (integral 0.0005 * 30 s * e per run).
// From a cold start (25 C ambient) to the default 35 C target the simulator's
// vial passes 34.4 C after about 10 min and is within 0.5 C after about 20 min
// (`thermalized` follows `thermalized_hold_s` later): the P term alone leaves
// an offset of about 1.6 C at the 0.4 duty that holds 35 C, which only the
// slow integral removes.
//
// IR sensor faults (the HAL no longer trips the heater on missing or
// implausible readings; the heater PWM runs in hardware, so a duty that held
// the culture a moment ago stays safe for a while):
//   * A reading is unusable if the IR thermometer did not answer (the HAL
//     already turns legacy's > 100 deg C glitches into "no answer"), if it is
//     outside [0, 80] deg C, or if it differs from the last usable reading
//     by more than 5 deg C + 2 deg C per minute since that reading (faster
//     than a reactor can change; the allowance grows so that a real change
//     during a long outage is accepted eventually).
//   * Unusable reading -> "fly blind": drop P and the MPC term, keep only the
//     integral, lowered by 0.02 on every such run (≈ 0.04 / min). The duty is
//     thus at most the decaying I and reaches 0 within 50 runs (25 min) at
//     the latest, with or without pumping (the MPC term is a feed-forward
//     guess from the last usable reading and would not decay). The run
//     succeeds; the fault is counted in thermostat.ir_faults and logged on
//     the first blind run and when the duty reaches 0, not on every run.
//   * The next usable reading resumes normal control with the lowered I.
//   * The HAL keeps its over-temperature cut-off (three usable readings in a
//     row above the cut-off) and the heater TTL.
//
// Thermalized (`thermal_step`, a pure function): the IR reading jumps by
// about +-1 deg C now and then, so `thermalized` is judged on a smoothed
// temperature, a first-order IIR filter (one float, `state.ir_smooth`, no
// buffer): the first usable reading after an activation initialises it, then
// on every usable reading
//   ir_smooth += a * (ir - ir_smooth),  a = 1 - exp(-dt / tau)
// with dt the time since the previous usable reading and tau =
// THERMALIZED_TAU_S (a script constant, 120 s; the pure function takes tau as
// a parameter, tau = 0 would switch the filter off, a = 1). `thermostat.thermalized` is true
// when |ir_smooth - target| <= `thermalized_tol` has held for
// `thermalized_hold_s`, measured at the control runs (every 30 s). A single
// outlier of d deg C moves ir_smooth by at most a * d (about 0.2 d at the
// default tau); a sustained offset shows up after a lag of about tau. The
// smoothed value is a temperature, so a target change needs no special
// handling: the new target is simply far from ir_smooth (or, if within the
// tolerance, the temperature is at the new target anyway). It is false
//   * while the thermostat is inactive (the export is not persisted: it goes
//     back to false at every deactivation and at a resume; the filter state
//     is reset too, and the first run after an activation starts the hold),
//   * on a blind run (no usable IR reading) and when `enabled` is false: the
//     filter is not updated, the hold restarts (the temperature is unknown,
//     so it cannot be claimed to be held; the next usable reading continues
//     from the old ir_smooth, with dt covering the gap),
//   * as soon as the smoothed temperature leaves the tolerance.
//
// Intended deviations from legacy:
//   * The MPC pumping factor is `pump1.rate` instead of
//     `Pump1.target * Pump1.ON * OD.ON` (pump1.rate is 0 when the turbidostat
//     is off, so the product is the same).
//   * IR faults: legacy kept regulating on the last value (stale) and took
//     the whole system down after 10 failed bus transfers; here the
//     controller flies blind with a decaying integral (above) and the HAL's
//     device-fault rules handle a dead bus.
//   * Thread supersede / stop-during-sleep logic is replaced by the runtime
//     (a stopped script's heater goes to 0).
//   * `read_temperatures()` is used instead of `MeasureTemp(M, 'IR')`.
//
// `thermostat_step`, `ir_usable` and `blind_step` are pure functions (map in,
// map out); `thermostat_step` is checked against
// tests/fixtures/vectors/thermostat.json.

describe(#{ title: "Thermostat", standard: true,
            description: "Keeps the culture at the target temperature (heater)." });
own(["heater"]);

export("target", #{ unit: "°C", min: 0.0, max: 50.0, default: 37.0,
                    writable: true, record: true, role: "temperature_setpoint",
                    label: "Target temperature", group: "Temperature", step: 0.5, precision: 1,
                    description: "Culture temperature set-point" });
export("enabled", #{ default: true, writable: true,
                     label: "Heating enabled", group: "Temperature",
                     description: "false: heater off" });
export("duty", #{ default: 0.0, record: true, label: "Heater duty", group: "Status", precision: 2,
                  description: "Last commanded heater duty" });
export("ir_faults", #{ default: 0, record: true, label: "IR faults", group: "Status", advanced: true,
                       description: "consecutive control runs without a usable IR reading" });
export("thermalized", #{ default: false, persist: false, label: "At target", group: "Status",
                         description: "the temperature has been at the target for the hold time" });
option("thermalized_tol", #{ unit: "°C", min: 0.0, max: 10.0, default: 0.5,
                             label: "At-target tolerance", group: "At target", step: 0.1, precision: 1,
                             description: "tolerance around the target for `thermalized`" });
option("thermalized_hold_s", #{ unit: "s", min: 0.0, max: 86400.0, default: 300.0,
                                label: "At-target hold time", group: "At target",
                                description: "how long the smoothed temperature stays within the tolerance for `thermalized`" });

const PERIOD = 30.0;
const IR_MIN = 0.0;          // plausible IR range, deg C
const IR_MAX = 80.0;
const IR_MAX_JUMP = 5.0;     // vs. the last usable reading, plus ...
const IR_MAX_DRIFT = 2.0 / 60.0;  // ... this per second since it (deg C/s)
const THERMALIZED_TAU_S = 120.0;  // time constant of the IR filter behind `thermalized`, s
const BLIND_DECAY = 0.02;    // integral decrease per run without a usable reading
on(every(PERIOD), "handle_tick");

persist.integral = 0.0;
persist.last_target = -1.0;
state.last_good_ir = 0.0;
state.last_good_t = -1.0;    // experiment time of the last usable reading (< 0: none)
state.faults = 0;
state.ir_smooth = 0.0;       // the filtered IR temperature (valid once last_good_t >= 0)
state.in_since = -1.0;       // experiment time since which ir_smooth was within the tolerance (< 0: not)

// i: #{ target, last, integral, dt, ir, external, pumping }
// -> #{ duty, on, integral, last }
fn thermostat_step(i) {
    let mpc = 0.0;
    if i.external > 0.0 {
        mpc = 2.5 * (i.ir - i.external) * i.pumping;
    }
    let e = i.target - i.ir;
    let integral = i.integral;
    let p = 0.0;
    if e.abs() < 2.0 {
        integral += 0.0005 * i.dt * e;
        p = 0.25 * e;
    } else {
        p = 0.5 * e;
    }
    if (i.target - i.last).abs() > 2.0 {
        integral = 0.0;              // big set-point jump
    } else if integral < 0.0 {
        integral = 0.0;
    } else if integral > 1.0 {
        integral = 1.0;
    }
    let u = p + integral + mpc;
    let on = true;
    if u > 1.0 {
        u = 1.0;
    } else if u < 0.0 {
        u = 0.0;
        on = false;
    }
    #{ duty: u, on: on, integral: integral, last: i.target }
}

// i: #{ ir (float or () if blind), usable, have (ir_smooth is valid), smooth,
//       dt (s since the last usable reading), target, since, now, tol, hold,
//       tau } -> #{ smooth, since, thermalized }
// `since`: when ir_smooth entered the tolerance (< 0: it is not within).
fn thermal_step(i) {
    let smooth = i.smooth;
    if !i.usable || i.ir == () { return #{ smooth: smooth, since: -1.0, thermalized: false }; }
    if !i.have {
        smooth = i.ir;
    } else {
        let a = 1.0;
        if i.tau > 0.0 { a = 1.0 - (-i.dt / i.tau).exp(); }
        smooth += a * (i.ir - smooth);
    }
    if (smooth - i.target).abs() > i.tol { return #{ smooth: smooth, since: -1.0, thermalized: false }; }
    let since = i.since;
    if since < 0.0 { since = i.now; }
    #{ smooth: smooth, since: since, thermalized: i.now - since >= i.hold }
}

// i: #{ ir (float or ()), have_last, last, age } -> bool
fn ir_usable(i) {
    if i.ir == () { return false; }
    if i.ir < IR_MIN || i.ir > IR_MAX { return false; }
    if i.have_last && (i.ir - i.last).abs() > IR_MAX_JUMP + IR_MAX_DRIFT * i.age {
        return false;
    }
    true
}

// i: #{ integral, .. } -> #{ duty, integral }
// Blind duty = the decaying integral only (no P, no MPC).
fn blind_step(i) {
    let integral = i.integral - BLIND_DECAY;
    if integral < 0.0 { integral = 0.0; }
    #{ duty: clamp(integral, 0.0, 1.0), integral: integral }
}

// Logged on the first blind run and when the duty reaches 0, not on every run.
fn warn_blind(ir, was, duty) {
    if state.faults == 1 {
        log_warn(`thermostat: no usable IR reading (${ir}), flying blind (duty decays to 0)`);
    } else if was > 0.0 && duty <= 0.0 {
        log_warn("thermostat: still no usable IR reading, heater duty has decayed to 0");
    }
}

// One run without a usable reading: the duty (the decaying integral, 0 if
// there never was a usable reading).
fn blind_run(ir, have_last) {
    let was = persist.integral;
    let duty = 0.0;
    if have_last {
        let b = blind_step(#{ integral: was });
        persist.integral = b.integral;
        duty = b.duty;
    }
    warn_blind(ir, was, duty);
    duty
}

fn handle_tick(ev) {
    if !thermostat.enabled {
        heater.duty = 0.0;
        thermostat.duty = 0.0;
        thermostat.thermalized = false;
        state.in_since = -1.0;
        return;
    }
    let t = read_temperatures();
    let have_last = state.last_good_t >= 0.0;
    let ok = ir_usable(#{ ir: t.ir, have_last: have_last, last: state.last_good_ir,
                          age: now() - state.last_good_t });
    if !ok {
        state.faults += 1;
        thermostat.ir_faults = state.faults;
        let duty = blind_run(t.ir, have_last);
        heater.duty = duty;
        thermostat.duty = duty;
        thermostat.thermalized = false;
        state.in_since = -1.0;
        return;
    }
    state.faults = 0;
    thermostat.ir_faults = 0;
    let gap = now() - state.last_good_t;
    state.last_good_ir = t.ir;
    state.last_good_t = now();
    let r = thermostat_step(#{
        target: thermostat.target,
        last: persist.last_target,
        integral: persist.integral,
        dt: PERIOD,
        ir: t.ir,
        external: temp.external,
        pumping: pump1.rate,
    });
    persist.integral = r.integral;
    persist.last_target = r.last;
    heater.duty = r.duty;
    thermostat.duty = r.duty;
    let th = thermal_step(#{
        ir: t.ir, usable: true, have: have_last, smooth: state.ir_smooth, dt: gap,
        target: thermostat.target, since: state.in_since, now: now(),
        tol: thermostat.thermalized_tol, hold: thermostat.thermalized_hold_s,
        tau: THERMALIZED_TAU_S,
    });
    state.ir_smooth = th.smooth;
    state.in_since = th.since;
    thermostat.thermalized = th.thermalized;
}
