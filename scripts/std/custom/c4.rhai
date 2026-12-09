// std/custom/c4.rhai -- legacy custom program C4: exponentially increasing UV.
//
// UV = 0.001 * exp(t * rategain), where t is the number of minutes (cycles)
// since the program started plus `start` (legacy: Custom.Status, which the
// program incremented every cycle).
//
// Requires `std/cycle.rhai`. Runs once per cycle. Owns: uv.
// Options: rategain  Params[0], default 0.01 (the legacy file gave none);
//          start     the initial time point (legacy Custom.Status), default 0.
// Exports: uv_level (record), timept (record).
// State: n (cycles run so far), seen.
// Deviation: the exponent is limited to 50 (the level is clamped to [0, 1]
// anyway); stopping the script switches the UV off.

own(["uv"]);

option("rategain", #{ min: -10.0, max: 10.0, default: 0.01 });
option("start", #{ min: 0.0, max: 100000.0, default: 0.0 });
export("uv_level", #{ default: 0.0, record: true });
export("timept", #{ default: 0.0, record: true });

on(every(5.0), "handle_tick");

state.n = 0;
state.seen = 0;

// p: #{ timept, rategain } -> #{ uv }
fn c4_step(p) {
    let x = p.timept * p.rategain;
    if x > 50.0 { x = 50.0; }
    #{ uv: 0.001 * x.exp() }
}

fn handle_tick(ev) {
    let n = cycle.cycles;
    if n == state.seen { return; }
    state.seen = n;
    let timept = c4.start + state.n;
    state.n += 1;
    let r = c4_step(#{ timept: timept, rategain: c4.rategain });
    let u = clamp(r.uv, 0.0, 1.0);
    uv.level = u;
    c4.uv_level = u;
    c4.timept = timept;
    log("C4 UV=" + u + " timept=" + timept);
}
