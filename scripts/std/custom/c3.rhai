// std/custom/c3.rhai -- legacy custom program C3: UV integral control mark 2.
//
// Like C2 plus a second high-gain integrator that only accumulates while
// |error| < 0.3, and an exponential output map UV = (exp(50 * u) - 1) / 50
// that makes the UV level rise steeply once u > 0.
//
// Requires `std/cycle.rhai` (with `cycle.zigzag` on). Runs once per cycle (event
// `cycle.measured`).
// Owns: uv.
// Options (legacy: InputParameters CSV Params[0..2], Custom.Status):
//   setpoint  growth-rate target (1/h), default 0.0
//   kp        Params[0], default 0.005
//   ki        Params[1], default 2e-5
//   ki2       Params[2], default 0.0 (the second integrator is off until set;
//             the legacy file gave no default)
// Exports: uv_level, integral, integral2 (record).
// State: integral, integral2 (legacy Custom.param2 / param3).
// Deviation: u is limited to <= 1 before the exponential (the output is
// clamped to [0, 1] anyway); legacy raised OverflowError for u > 14.

describe(#{ title: "C3: UV growth-rate control (mark 2)",
            description: "C2 plus a second integrator and an exponential output map. Needs zigzag on in the cycle." });
needs(["cycle"]);
own(["uv"]);

option("setpoint", #{ min: -10.0, max: 10.0, default: 0.0, description: "growth-rate target (1/h)", label: "Growth-rate target", group: "Control", step: 0.05 });
option("kp", #{ min: -1000.0, max: 1000.0, default: 0.005, label: "Proportional gain", group: "Control", advanced: true });
option("ki", #{ min: -1000.0, max: 1000.0, default: 0.00002, label: "Integral gain", group: "Control", advanced: true });
option("ki2", #{ min: -1000.0, max: 1000.0, default: 0.0, label: "Second integral gain", group: "Control", advanced: true });
export("uv_level", #{ default: 0.0, record: true, label: "UV level", group: "Status", precision: 4 });
export("integral", #{ default: 0.0, record: true, label: "Integral", group: "Status", advanced: true });
export("integral2", #{ default: 0.0, record: true, label: "Second integral", group: "Status", advanced: true });

on(event("cycle.measured"), "handle_measured");

persist.integral = 0.0;
persist.integral2 = 0.0;

// p: #{ growth, setpoint, kp, ki, ki2, integral, integral2 }
// -> #{ uv, integral, integral2 }
fn c3_step(p) {
    let error = p.setpoint - p.growth;
    let integral = p.integral + error * p.ki;
    if integral > 0.0 { integral = 0.0; }
    let integral2 = p.integral2;
    if error.abs() < 0.3 {
        integral2 = p.integral2 + error * p.ki2;   // high-gain integrator near the target
    }
    if integral2 > 0.0 { integral2 = 0.0; }
    let u = -1.0 * (p.kp * error + integral + integral2);
    if u > 1.0 { u = 1.0; }
    let m = 50.0;
    #{ uv: (1.0 / m) * ((m * u).exp() - 1.0), integral: integral, integral2: integral2 }
}

fn handle_measured(info) {
    let r = c3_step(#{ growth: cycle.growth_rate, setpoint: c3.setpoint, kp: c3.kp,
                       ki: c3.ki, ki2: c3.ki2, integral: persist.integral,
                       integral2: persist.integral2 });
    persist.integral = r.integral;
    persist.integral2 = r.integral2;
    let u = clamp(r.uv, 0.0, 1.0);
    hw.uv.level = u;
    c3.uv_level = u;
    c3.integral = r.integral;
    c3.integral2 = r.integral2;
    log("C3 UV=" + u + " integral=" + r.integral);
}
