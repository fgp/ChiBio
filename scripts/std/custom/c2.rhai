// std/custom/c2.rhai -- legacy custom program C2: UV integral control of the
// growth rate.
//
// UV = -(KP * error + integral), error = setpoint - growth rate, with an
// anti-windup that keeps the integral <= 0. The growth rate comes from
// `cycle.growth_rate` (so enable `cycle.zigzag`). The UV level is clamped to
// [0, 1] (legacy SetOutputTarget did the same).
//
// Requires `std/cycle.rhai`. Runs once per cycle (event `cycle.measured`).
// Owns: uv.
// Options (legacy: InputParameters CSV Params[0..1], Custom.Status):
//   setpoint  growth-rate target in 1/h (legacy Custom.Status), default 0.0
//   kp        Params[0], default 0.005 (legacy comment: "~0.005")
//   ki        Params[1], default 2e-5 (legacy comment: "~2e-5")
// Exports: uv_level (record), integral (record).
// State: integral (legacy Custom.param2).
// Deviation: none in the algorithm; stopping the script switches the UV off
// (runtime), legacy left it on.

describe(#{ title: "C2: UV growth-rate control",
            description: "UV integral control of the growth rate. Needs zigzag on in the cycle." });
needs(["cycle"]);
own(["uv"]);

option("setpoint", #{ min: -10.0, max: 10.0, default: 0.0, description: "growth-rate target (1/h)", label: "Growth-rate target", group: "Control", step: 0.05 });
option("kp", #{ min: -1000.0, max: 1000.0, default: 0.005, label: "Proportional gain", group: "Control", advanced: true });
option("ki", #{ min: -1000.0, max: 1000.0, default: 0.00002, label: "Integral gain", group: "Control", advanced: true });
export("uv_level", #{ default: 0.0, record: true, label: "UV level", group: "Status", precision: 4 });
export("integral", #{ default: 0.0, record: true, label: "Integral", group: "Status", advanced: true });

on(event("cycle.measured"), "handle_measured");

persist.integral = 0.0;

// p: #{ growth, setpoint, kp, ki, integral } -> #{ uv, integral }
fn c2_step(p) {
    let error = p.setpoint - p.growth;
    let integral = p.integral + error * p.ki;
    if integral > 0.0 { integral = 0.0; }
    let uv = -1.0 * (p.kp * error + integral);
    #{ uv: uv, integral: integral }
}

fn handle_measured(info) {
    let r = c2_step(#{ growth: cycle.growth_rate, setpoint: c2.setpoint,
                       kp: c2.kp, ki: c2.ki, integral: persist.integral });
    persist.integral = r.integral;
    let u = clamp(r.uv, 0.0, 1.0);
    hw.uv.level = u;
    c2.uv_level = u;
    c2.integral = r.integral;
    log("C2 UV=" + u + " integral=" + r.integral);
}
