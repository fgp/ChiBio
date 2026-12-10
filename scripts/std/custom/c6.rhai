// std/custom/c6.rhai -- legacy custom program C6: UV dosing, constant dose
// after the third doubling.
//
// Identical to C5 (see there) except that the number of doublings is capped
// at 3: doses are dose0, 2*dose0, 4*dose0, 8*dose0, 8*dose0, ... seconds at
// full power (below 30 s: 30 s at power dose/30), one every 300 cycles at
// time point t with t % 300 == 2.
//
// Requires `std/cycle.rhai`. Runs once per cycle (event
// `cycle.pumped_out`). Owns: uv.
// Options: dose0 (Params[0], default 30 s), start (legacy Custom.Status,
//   default 0), max_dose_s (NEW safety limit, default 3600 s).
// Exports: uv_level (record), timept, dose_s.
// State: n, timept.
// Deviation: as C5 (`max_dose_s`, HAL-timed UV pulses instead of sleeping).

describe(#{ title: "C6: UV dosing, constant dose",
            description: "Like C5, but the dose stops doubling after the third doubling." });
needs(["cycle"]);
own(["uv"]);

option("dose0", #{ min: 0.0, max: 3600.0, default: 30.0, unit: "s", label: "First dose", group: "UV" });
option("start", #{ min: 0.0, max: 1000000.0, default: 0.0, label: "Start time point", group: "UV" });
option("max_dose_s", #{ min: 1.0, max: 86400.0, default: 3600.0, unit: "s", label: "Largest dose", group: "UV" });
export("uv_level", #{ default: 0.0, record: true, label: "UV level", group: "Status", precision: 4 });
export("timept", #{ default: 0.0, record: true, label: "Time point", group: "Status", advanced: true });
export("dose_s", #{ default: 0.0, unit: "s", label: "Current dose", group: "Status" });

const TIMELENGTH = 300;     // minutes between doses
const MAX_ITERS = 3;
on(event("cycle.pumped_out"), "handle_pumped_out");
on(event("c6.dose_done"), "handle_dose_done");

persist.n = 0;
persist.timept = 0;

// p: #{ timept (int), dose0, max_iters }
// -> () when no dose is due, else #{ iters, dose, level, duration }
fn dose_step(p) {
    if p.timept % TIMELENGTH != 2 { return (); }
    let iters = p.timept / TIMELENGTH;
    if iters > p.max_iters { iters = p.max_iters; }
    let dose = p.dose0 * (2.0 ** iters.to_float());   // seconds at power 1
    let level = 1.0;
    if dose < 30.0 {
        level = dose / 30.0;
        dose = 30.0;
    }
    #{ iters: iters, dose: dose, level: level, duration: dose }
}

// After pump2's on-time of each cycle (legacy: sleep(Pump2Ontime) before
// the check): count the time point, and dose if one is due.
fn handle_pumped_out(info) {
    persist.timept = (c6.start + persist.n).to_int();
    persist.n += 1;
    c6.timept = persist.timept.to_float();
    let r = dose_step(#{ timept: persist.timept, dose0: c6.dose0, max_iters: MAX_ITERS });
    if r == () { return; }
    let d = r.duration;
    if d > c6.max_dose_s { d = c6.max_dose_s; }
    log("C6 dose " + d + " s at power " + r.level + ", iteration " + r.iters);
    if r.level <= 0.0 || d <= 0.0 { return; }
    pulse("uv", r.level, d, #{ done: "dose_done" });   // HAL-timed
    c6.uv_level = r.level;
    c6.dose_s = d;
}

fn handle_dose_done(info) {
    c6.uv_level = 0.0;
}
