// std/custom/c4.rhai -- legacy custom program C4: exponentially increasing UV.
//
// UV = 0.001 * exp(t * rategain), where t is the number of minutes (cycles)
// since the program started plus `start` (legacy: Custom.Status, which the
// program incremented every cycle).
//
// Requires `std/cycle.rhai`. Runs once per cycle (event `cycle.measured`).
// Owns: uv.
// Options: rategain  Params[0], default 0.01 (the legacy file gave none);
//          start     the initial time point (legacy Custom.Status), default 0.
// Exports: uv_level (record), timept (record).
// State: n (cycles run so far).
// Deviation: the exponent is limited to 50 (the level is clamped to [0, 1]
// anyway); stopping the script switches the UV off.

describe(#{ title: "C4: exponentially increasing UV",
            description: "UV rises exponentially with the time since the program started." });
needs(["cycle"]);
own(["uv"]);

option("rategain", #{ min: -10.0, max: 10.0, default: 0.01, label: "Rate gain", group: "UV", step: 0.001 });
option("start", #{ min: 0.0, max: 100000.0, default: 0.0, label: "Start time point", group: "UV" });
export("uv_level", #{ default: 0.0, record: true, label: "UV level", group: "Status", precision: 4 });
export("timept", #{ default: 0.0, record: true, label: "Time point", group: "Status", advanced: true });

on(event("cycle.measured"), "handle_measured");

persist.n = 0;

// p: #{ timept, rategain } -> #{ uv }
fn c4_step(p) {
    let x = p.timept * p.rategain;
    if x > 50.0 { x = 50.0; }
    #{ uv: 0.001 * x.exp() }
}

fn handle_measured(info) {
    let timept = c4.start + persist.n;
    persist.n += 1;
    let r = c4_step(#{ timept: timept, rategain: c4.rategain });
    let u = clamp(r.uv, 0.0, 1.0);
    hw.uv.level = u;
    c4.uv_level = u;
    c4.timept = timept;
    log("C4 UV=" + u + " timept=" + timept);
}
