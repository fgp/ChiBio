// std/custom/c1.rhai -- legacy custom program C1: optogenetic integral control.
//
// Keeps the FP1 emission ratio (`cycle.fp1_emit1`, the "GFP" signal) at a
// set-point by switching a green LED (LEDD) and a red LED (LEDF) for a
// fraction of 30 s per cycle (legacy `CustomLEDCycle`): far below the
// set-point: green on fully, red off; far above: red on fully; within the
// +-0.0075 dead band: red full, green = balance + KP*error + integral.
//
// Requires `std/cycle.rhai` (with FP1 enabled). Polls `cycle.cycles` every 5 s
// and runs once per cycle after the measurement (legacy started the program
// as a thread right after the regulation step). Do not attach together with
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
// State: integral (legacy Custom.param3), seen.
//
// Intended deviations: the LEDs are switched with one-shot timers instead of
// sleeping threads; `green` is not clamped for the display (legacy printed it
// unclamped) but the on-time is.

own(["led_d", "led_f"]);

option("setpoint", #{ min: 0.0, max: 1000.0, default: 0.0, description: "FP1 emit1 set-point" });
option("balance", #{ min: 0.0, max: 1.0, default: 0.5 });
option("ki", #{ min: -1000.0, max: 1000.0, default: 0.0 });
option("kp", #{ min: -1000.0, max: 1000.0, default: 0.0 });
option("green_level", #{ min: 0.0, max: 1.0, default: 0.1 });
option("red_level", #{ min: 0.0, max: 1.0, default: 0.1 });
export("green", #{ default: 0.0, record: true });
export("red", #{ default: 0.0, record: true });
export("integral", #{ default: 0.0, record: true });

on(every(5.0), "handle_tick");

state.integral = 0.0;
state.seen = 0;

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

fn handle_tick(ev) {
    let n = cycle.cycles;
    if n == state.seen { return; }
    state.seen = n;
    let r = c1_step(#{ gfp: cycle.fp1_emit1, setpoint: c1.setpoint, balance: c1.balance,
                       ki: c1.ki, kp: c1.kp, integral: state.integral });
    state.integral = r.integral;
    c1.green = r.green;
    c1.red = r.red;
    c1.integral = r.integral;
    log("C1 green=" + r.green + " red=" + r.red + " integral=" + r.integral);
    let g = clamp(r.green, 0.0, 1.0) * 30.0;
    let rd = clamp(r.red, 0.0, 1.0) * 30.0;
    led_d.level = 0.0;
    led_f.level = 0.0;
    if g > 0.0 {
        led_d.level = c1.green_level;
        on(after(g), "handle_green_done");
    }
    if rd > 0.0 {
        led_f.level = c1.red_level;
        on(after(rd), "handle_red_done");
    }
}

fn handle_green_done(ev) { led_d.level = 0.0; }
fn handle_red_done(ev) { led_f.level = 0.0; }
