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
// Reads:     temp.external, pump1.rate (the MPC term; written by `cycle`).
// State:     integral, last_target, last_good_ir, last_good_t, faults.
//
// Behaviour (legacy constants):
//   e = target - IR; |e| < 2: P = 0.25 e, I += 0.0005 * 30 * e;  else P = 0.5 e
//   I reset to 0 on a set-point jump > 2 deg C (and on the first run, because
//   last_target starts at -1 as in legacy), else clamped to [0, 1]
//   MPC = 2.5 * (IR - external) * pump1.rate   (only when external > 0)
//   duty = clamp(P + I + MPC, 0, 1)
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
//   * Unusable reading -> "fly blind": keep the steady-state part of the duty,
//     i.e. drop P and keep I + MPC (MPC with the last usable IR), and lower I
//     by 0.02 on every such run (≈ 0.04 / min), so a long fault ramps the
//     heater down instead of holding or running away. The run succeeds; the
//     fault is logged and counted in thermostat.ir_faults.
//   * The blind flight is bounded: the MPC term does not decay, so after
//     `BLIND_MAX_RUNS` (10, = 5 min) consecutive runs without a usable
//     reading the duty is 0 and stays 0 until a usable reading returns
//     (nothing else bounds it: the script is healthy, so the lease and the
//     heater TTL are renewed). Logged on the first blind run and at the
//     switch-off, not on every run.
//   * The next usable reading resumes normal control with the lowered I.
//   * The HAL keeps its over-temperature cut-off (three usable readings in a
//     row above the cut-off) and the heater TTL.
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

export("target", #{ unit: "°C", min: 0.0, max: 50.0, default: 37.0,
                    writable: true, record: true, role: "temperature_setpoint",
                    description: "Culture temperature set-point" });
export("enabled", #{ default: true, writable: true,
                     description: "false: heater off" });
export("duty", #{ default: 0.0, record: true, description: "Last commanded heater duty" });
export("ir_faults", #{ default: 0, record: true,
                       description: "consecutive control runs without a usable IR reading" });
own(["heater"]);

const PERIOD = 30.0;
const IR_MIN = 0.0;          // plausible IR range, deg C
const IR_MAX = 80.0;
const IR_MAX_JUMP = 5.0;     // vs. the last usable reading, plus ...
const IR_MAX_DRIFT = 2.0 / 60.0;  // ... this per second since it (deg C/s)
const BLIND_DECAY = 0.02;    // integral decrease per run without a usable reading
const BLIND_MAX_RUNS = 10;   // consecutive runs without a usable IR reading before the heater goes off
on(every(PERIOD), "handle_tick");

state.integral = 0.0;
state.last_target = -1.0;
state.last_good_ir = 0.0;
state.last_good_t = -1.0;    // experiment time of the last usable reading (< 0: none)
state.faults = 0;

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

// i: #{ ir (float or ()), have_last, last, age } -> bool
fn ir_usable(i) {
    if i.ir == () { return false; }
    if i.ir < IR_MIN || i.ir > IR_MAX { return false; }
    if i.have_last && (i.ir - i.last).abs() > IR_MAX_JUMP + IR_MAX_DRIFT * i.age {
        return false;
    }
    true
}

// i: #{ integral, ir (last usable reading), external, pumping }
// -> #{ duty, integral }
fn blind_step(i) {
    let integral = i.integral - BLIND_DECAY;
    if integral < 0.0 { integral = 0.0; }
    let mpc = 0.0;
    if i.external > 0.0 {
        mpc = 2.5 * (i.ir - i.external) * i.pumping;
    }
    #{ duty: clamp(integral + mpc, 0.0, 1.0), integral: integral }
}

// Logged on the first blind run and at the switch-off only, not on every run.
fn warn_blind(ir) {
    if state.faults == 1 {
        log_warn(`thermostat: no usable IR reading (${ir}), flying blind (heater off after ${BLIND_MAX_RUNS} runs)`);
    } else if state.faults == BLIND_MAX_RUNS + 1 {
        log_warn(`thermostat: still no usable IR reading after ${BLIND_MAX_RUNS} runs, heater switched off until a usable reading returns`);
    }
}

fn handle_tick(ev) {
    if !thermostat.enabled {
        heater.duty = 0.0;
        thermostat.duty = 0.0;
        return;
    }
    let t = read_temperatures();
    let have_last = state.last_good_t >= 0.0;
    let ok = ir_usable(#{ ir: t.ir, have_last: have_last, last: state.last_good_ir,
                          age: now() - state.last_good_t });
    if !ok {
        state.faults += 1;
        thermostat.ir_faults = state.faults;
        let duty = 0.0;
        let bi = #{ integral: state.integral, ir: state.last_good_ir,
                    external: temp.external, pumping: pump1.rate };
        if have_last && state.faults <= BLIND_MAX_RUNS {
            let b = blind_step(bi);
            state.integral = b.integral;
            duty = b.duty;
        }
        warn_blind(t.ir);
        heater.duty = duty;
        thermostat.duty = duty;
        return;
    }
    state.faults = 0;
    thermostat.ir_faults = 0;
    state.last_good_ir = t.ir;
    state.last_good_t = now();
    let r = thermostat_step(#{
        target: thermostat.target,
        last: state.last_target,
        integral: state.integral,
        dt: PERIOD,
        ir: t.ir,
        external: temp.external,
        pumping: pump1.rate,
    });
    state.integral = r.integral;
    state.last_target = r.last;
    heater.duty = r.duty;
    thermostat.duty = r.duty;
}
