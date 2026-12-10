// std/custom/c5.rhai -- legacy custom program C5: UV dosing, doubling dose.
//
// Every 300 cycles (minutes), at time point t with t % 300 == 2, UV is given
// a dose of `dose0 * 2^(t / 300)` seconds at full power (a dose below 30 s is
// given as 30 s at power dose/30). The dose starts after pump2's on-time of
// the current cycle (legacy: sleep(Pump2Ontime) before the check) and runs
// for its duration; no thread sleeps: a HAL-timed UV pulse does the work.
//
// Requires `std/cycle.rhai`. Runs once per cycle (event `cycle.pumped_out`).
// Owns: uv.
// Options (legacy: InputParameters CSV Params[0], Custom.Status):
//   dose0       Params[0]: base dose in seconds at full power, default 30
//   start       the initial time point (legacy Custom.Status), default 0
//   max_dose_s  safety limit on a dose's duration, default 3600 (NEW)
// Exports: uv_level (record), timept, dose_s (the last dose).
// State: n, timept.
// Deviation: `max_dose_s` caps the (otherwise unbounded, doubling) dose; the
// timing of a dose within the cycle is the same as legacy (it starts on the
// event `cycle.pumped_out`).

describe(#{ title: "C5: UV dosing, doubling dose",
            description: "A UV dose every 300 cycles, doubling each time." });
needs(["cycle"]);
own(["uv"]);

option("dose0", #{ min: 0.0, max: 3600.0, default: 30.0, unit: "s", label: "First dose", group: "UV" });
option("start", #{ min: 0.0, max: 1000000.0, default: 0.0, label: "Start time point", group: "UV" });
option("max_dose_s", #{ min: 1.0, max: 86400.0, default: 3600.0, unit: "s", label: "Largest dose", group: "UV" });
export("uv_level", #{ default: 0.0, record: true, label: "UV level", group: "Status", precision: 4 });
export("timept", #{ default: 0.0, record: true, label: "Time point", group: "Status", advanced: true });
export("dose_s", #{ default: 0.0, unit: "s", label: "Current dose", group: "Status" });

const TIMELENGTH = 300;     // minutes between doses
const MAX_ITERS = 1000000;  // no cap on the doubling (C6 caps at 3)
on(event("cycle.pumped_out"), "handle_pumped_out");
on(event("c5.dose_done"), "handle_dose_done");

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
    persist.timept = (c5.start + persist.n).to_int();
    persist.n += 1;
    c5.timept = persist.timept.to_float();
    let r = dose_step(#{ timept: persist.timept, dose0: c5.dose0, max_iters: MAX_ITERS });
    if r == () { return; }
    let d = r.duration;
    if d > c5.max_dose_s { d = c5.max_dose_s; }
    log("C5 dose " + d + " s at power " + r.level + ", iteration " + r.iters);
    if r.level <= 0.0 || d <= 0.0 { return; }
    pulse("uv", r.level, d, #{ done: "dose_done" });   // HAL-timed
    c5.uv_level = r.level;
    c5.dose_s = d;
}

fn handle_dose_done(info) {
    c5.uv_level = 0.0;
}
