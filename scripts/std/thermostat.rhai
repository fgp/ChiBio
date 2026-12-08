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
// Reads:     temp.external, pump1.rate (the MPC term; written by `cycle`).
// State:     integral, last_target.
//
// Behaviour (legacy constants):
//   e = target - IR; |e| < 2: P = 0.25 e, I += 0.0005 * 30 * e;  else P = 0.5 e
//   I reset to 0 on a set-point jump > 2 deg C (and on the first run, because
//   last_target starts at -1 as in legacy), else clamped to [0, 1]
//   MPC = 2.5 * (IR - external) * pump1.rate   (only when external > 0)
//   duty = clamp(P + I + MPC, 0, 1)
//
// Intended deviations from legacy:
//   * The MPC pumping factor is `pump1.rate` instead of
//     `Pump1.target * Pump1.ON * OD.ON` (pump1.rate is 0 when the turbidostat
//     is off, so the product is the same).
//   * If the IR thermometer does not answer, the heater is switched off and
//     the run fails (legacy used a stale value). Three failed runs in a row
//     fail the script; the HAL's own TTL / interlock is the second barrier.
//   * Thread supersede / stop-during-sleep logic is replaced by the runtime
//     (a stopped script's heater goes to 0).
//   * `read_temperatures()` is used instead of `MeasureTemp(M, 'IR')`.
//
// `thermostat_step` is a pure function (map in, map out) so it can be checked
// against tests/fixtures/vectors/thermostat.json.

export("target", #{ unit: "°C", min: 0.0, max: 50.0, default: 37.0,
                    writable: true, record: true, role: "temperature_setpoint",
                    description: "Culture temperature set-point" });
export("enabled", #{ default: true, writable: true,
                     description: "false: heater off" });
export("duty", #{ default: 0.0, record: true, description: "Last commanded heater duty" });
own(["heater"]);

const PERIOD = 30.0;
on(every(PERIOD), "control");

state.integral = 0.0;
state.last_target = -1.0;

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

fn control(ev) {
    if !thermostat.enabled {
        heater.duty = 0.0;
        thermostat.duty = 0.0;
        return;
    }
    let t = read_temperatures();
    if t.ir == () {
        heater.duty = 0.0;
        thermostat.duty = 0.0;
        throw "IR thermometer did not answer";
    }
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
