// std/custom/c1.rhai -- legacy custom program C1: optogenetic integral control.
//
// Keeps the FP1 emission ratio (`cycle.fp1_emit1`, the "GFP" signal) at a
// set-point by switching a green LED (LEDD) and a red LED (LEDF) for a
// fraction of 30 s per cycle (legacy `CustomLEDCycle`): far below the
// set-point: green on fully, red off; far above: red on fully; within the
// +-0.0075 dead band: red full, green = balance + KP*error + integral.
//
// Requires `std/cycle.rhai` (with FP1 enabled). Runs once per cycle on the
// event `cycle.measured` (legacy started the program as a thread right after
// the regulation step). Do not attach together with
// `std/light.rhai` (both own led_d / led_f).
//
// Owns: led_d, led_f.
// Options (legacy: InputParameters_M0.csv "Params" row and Custom.Status;
// the Python-3 CSV bug is gone):
//   setpoint      GFP set-point (legacy Custom.Status)
//   balance       Params[0]: green level for 50 % expression, default 0.5
//   ki            Params[1]: integral gain, default 0.0
//   kp            Params[2]: proportional gain, default 0.0
//   green_level, red_level: LED intensities while on (legacy: the LED's own
//                 target, default 0.1)
// Exports: green, red (fractions of 30 s, record), integral (record).
// State: integral (legacy Custom.param3).
//
// Intended deviations: the LEDs are switched with HAL-timed pulses instead
// of sleeping threads; `green` is not clamped for the display (legacy printed it
// unclamped) but the on-time is.

describe(#{ title: "C1: optogenetic control",
            description: "Integral control of the FP1 emission with a green (LEDD) and a red (LEDF) LED. Needs FP1 enabled in the cycle." });
needs(["cycle"]);
own(["led_d", "led_f"]);

option("setpoint", #{ min: 0.0, max: 1000.0, default: 0.0, description: "FP1 emit1 set-point", label: "FP1 emission set-point", group: "Control", precision: 3 });
option("balance", #{ min: 0.0, max: 1.0, default: 0.5, label: "Balance", group: "Control", step: 0.05, precision: 2 });
option("ki", #{ min: -1000.0, max: 1000.0, default: 0.0, label: "Integral gain", group: "Control", advanced: true });
option("kp", #{ min: -1000.0, max: 1000.0, default: 0.0, label: "Proportional gain", group: "Control", advanced: true });
option("green_level", #{ min: 0.0, max: 1.0, default: 0.1, label: "Green LED intensity", group: "Light", step: 0.05, precision: 2 });
option("red_level", #{ min: 0.0, max: 1.0, default: 0.1, label: "Red LED intensity", group: "Light", step: 0.05, precision: 2 });
export("green", #{ default: 0.0, record: true, label: "Green LED share", group: "Status", precision: 3 });
export("red", #{ default: 0.0, record: true, label: "Red LED share", group: "Status", precision: 3 });
export("integral", #{ default: 0.0, record: true, label: "Integral", group: "Status", advanced: true });

on(event("cycle.measured"), "handle_measured");

persist.integral = 0.0;

// p: #{ gfp, setpoint, balance, ki, kp, integral } -> #{ green, red, integral }
fn c1_step(p) {
    let error = p.setpoint - p.gfp;
    let green = 0.0;
    let red = 0.0;
    let integral = 0.0;
    if error > 0.0075 {
        green = 1.0;
    } else if error < -0.0075 {
        red = 1.0;
    } else {
        red = 1.0;
        integral = p.integral + error * p.ki;
        green = p.balance + p.kp * error + integral;
    }
    #{ green: green, red: red, integral: integral }
}

fn handle_measured(info) {
    let r = c1_step(#{ gfp: cycle.fp1_emit1, setpoint: c1.setpoint, balance: c1.balance,
                       ki: c1.ki, kp: c1.kp, integral: persist.integral });
    persist.integral = r.integral;
    c1.green = r.green;
    c1.red = r.red;
    c1.integral = r.integral;
    log("C1 green=" + r.green + " red=" + r.red + " integral=" + r.integral);
    let g = clamp(r.green, 0.0, 1.0) * 30.0;
    let rd = clamp(r.red, 0.0, 1.0) * 30.0;
    // HAL-timed pulses (a new one replaces the previous cycle's).
    if g > 0.0 && c1.green_level > 0.0 { pulse("led_d", c1.green_level, g); }
    if rd > 0.0 && c1.red_level > 0.0 { pulse("led_f", c1.red_level, rd); }
}
