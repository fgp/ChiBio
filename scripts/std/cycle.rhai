// std/cycle.rhai -- the experiment cycle (legacy `runExperiment` + `RegulateOD`
// + `Zigzag` + `MeasureOD` / `MeasureFP`) as ONE script.
//
// A cycle every 60 s (`PERIOD`) as a chain of handlers (there is no sleep:
// a handler's writes take effect when it returns, so each wait ends a
// handler):
//   `handle_tick` (every 5 s, `TICK_S`): starts a cycle when
//              * the previous cycle has ended (`state.cycle_ended`),
//              * `PERIOD` has passed since the previous cycle's start, and
//              * the culture has been stirred for `min_mix_s` since the
//                previous pump-out (if stirring is on).
//              Start: stir off; emit `started`; `handle_settled` after 5 s
//              (the liquid settles).
//   `handle_settled`: measures: 4 laser readings, temperatures, FP1..FP3
//              for the enabled ones
//   `handle_measured`: 1. OD = the mean of the ODs of the 4 readings, as
//                 legacy (`od_from_raw` per reading: the experiment's
//                 `od_calibration.zero` and `hw.od.cal_a` / `hw.od.cal_b`)
//              2. regulation (mode turbidostat / chemostat): pump1 / pump2
//                 rates
//              3. emit `measured` (the light and custom programs react)
//              4. pump2 pumps out for its on-time (`pump_run`, timed by
//                 the HAL); no stirring while pumping out
//   `handle_pumpout_done` (pump2's completion): continue in
//              `handle_pumped_out` 0.5 s later (legacy)
//   `handle_pumped_out`: emit `pumped_out`; stir back on; the cycle has
//              ended.
//
// `state.cycle_ended` is when the running cycle is expected to have ended
// (0: it has): at the start, the settle + a bound on the measurement; when
// pump2 starts, its run time + 0.5 s; plus `END_SLACK_S`. So a long pump-out
// (chemostat with a high chemostat_p1) delays the next cycle instead of
// overlapping it: no measurement and no stirring while pumping out. If the
// expected end passes without the cycle ending (pump2's completion lost in a
// reactor process restart, a failed handler), the next cycle starts anyway.
// A delayed cycle is logged once (a warning, with the reason).
// Normally (turbidostat: pump-out ≤ 16 s) the cycle starts every 60 s, as in
// legacy.
//
// Events (docs/controlscripts.md, "Events and handlers"; others subscribe with on(event("cycle.<name>"), ..)):
//   cycle.started     the stirrer goes off for settling and measuring
//   cycle.measured    measurement and regulation done; cycle.od, cycle.fp*,
//                     cycle.growth_rate and cycle.cycles are this cycle's
//   cycle.pumped_out  pump2's run of this cycle has ended (+ 0.5 s)
// (not emitted for a cycle whose measurement failed).
//
// Owns: stir, pump1, pump2.
//
// Activation: refused ("OD not calibrated in this experiment: run the
// calibration first") unless `od_calibration.calibrated` (the `std/od_calibration`
// script must be loaded). There is no `enabled`
// option: switching the script on and off is the activation.
//
// Options (user parameters; the legacy UI controls):
//   mode             "turbidostat" | "chemostat" | "off"  (legacy OD.ON /
//                    Chemostat.ON); "off": no regulation, pumps 0.
//   od_target        OD set-point (export, writable; legacy OD.target)
//   chemostat_p1     pump1 rate in chemostat mode (legacy Chemostat.p1)
//   zigzag           bool, legacy Zigzag.ON;  zigzag_width = Zigzag.Zig (0.04)
//   volume_ml        culture volume (legacy Volume.target; min 1: legacy 0
//                    crashed with ZeroDivisionError)
//   stir_on, stir_level   stirring on/off and level (legacy Stir)
//   min_mix_s        minimum stirring time between a pump-out and the next
//                    cycle's start (s; 0: none, like legacy)
//   pump1_direction, pump2_direction   +1 forward (default) / -1 reverse
//   fp1_enabled, fp1_led, fp1_base_band, fp1_emit1_band, fp1_emit2_band
//   ("OFF" = unused), fp1_gain (AS7341 gain index 0..10, legacy "x10" = 10);
//   same for fp2_* (LEDD, nm583, nm620) and fp3_* (LEDE, nm620, nm670).
// Exports (written by the script):
//   od, growth_rate (1/h, zigzag estimator), fpN_base / fpN_emit1 / fpN_emit2,
//   cycles (number of the current cycle, set after the measurement),
//   od_target (the set-point; writable).
// Records (record()): od, od_target, growth_rate, pump1 / pump2
//   rates, fp values.
// State: cycles, integral, integral2, last_od, have_last, p1_hist, zz_target,
//   zz_switch; the running cycle: started (its number), ev_dt (time since
//   the previous cycle's start), ev_dt_reliable, start_t, dt_ok (no
//   unreliable tick since start_t), measuring, cycle_ended, mixed_since (when stirring
//   resumed), delay_warned.
//
// Legacy quirks kept (see tests/fixtures/README.md):
//   * pump1 is 0 in the first 2 cycles;  pump2 = 4 * pump1 + 0.07;
//     cycles % 5 == 1 flushes with pump2 = 0.25;
//   * the `pastpumping` check after cycle 15 sums |pump1| of the current
//     cycle and of the 9 records before the most recent one (the most recent
//     record is excluded) and stops both pumps when it is exactly 0;
//   * zigzag swaps the OD target for the duration of the regulation step and
//     restores it afterwards.
//
// Intended deviations from legacy:
//   * Time between measurements is start to start, like legacy's
//     time.record difference. When it is unknown (first cycle, clock not
//     reliable after a resume) or a large gap (> 3 periods, e.g. downtime),
//     pump1 is 0 for that cycle and the zigzag growth-rate estimator skips
//     its update. Integrators are untouched.
//   * The zigzag growth estimate scales with the real `info.dt` (3600 / dt)
//     instead of a fixed 60 per hour.
//   * Legacy crashes are fixed: volume <= 0 gives pump1 = 0 (and the option
//     has min 1); `pastpumping` with fewer than 10 history entries sums what
//     exists (legacy IndexError); dt == 0 gives growth 0 (legacy caught the
//     ZeroDivisionError the same way).
//   * pump2 is clamped to [-1, 1] (chemostat_p1 near 1 would give > 1).
//   * A failed measurement restores the stirrer, stops pump1, logs the
//     error and skips the cycle's regulation (the run itself succeeds, so
//     these writes apply; legacy crashed or exited).
//   * pump2 pumps out as one HAL-timed run per cycle (`pump_run`) instead
//     of the slow PWM. A cycle starts only after the previous one has ended
//     and the culture has been mixed for `min_mix_s` (above); legacy slept
//     through the pump-out and started the next cycle right after.
//   * Pump3/4, the `biofilm` spectra and the terminal text are not ported;
//     `record()` replaces the legacy record lists / CSV.
//
// `regulate_od`, `zigzag_step` are pure functions (map in, map out): the
// characterisation tests replay tests/fixtures/vectors against them.

describe(#{ title: "Cycle", standard: true,
            description: "The experiment cycle every minute: OD measurement, turbidostat / chemostat regulation, pumps, stirring, fluorescence." });
needs(["od_calibration"]);
own(["stir", "pump1", "pump2"]);
on(activate, "check_calibrated");
on(event("cycle.pumpout_done"), "handle_pumpout_done");

const PERIOD = 60.0;
const TICK_S = 5.0;            // how often the start conditions are checked
const SETTLE_S = 5.0;
const MEASURE_MAX_S = 60.0;    // bound on the measurement, for `cycle_ended`
const END_SLACK_S = 2.0;       // slack on the expected end of a cycle
on(every(TICK_S), "handle_tick");

option("mode", #{ default: "turbidostat", label: "Mode", group: "Regulation",
                  choices: ["turbidostat", "chemostat", "off"],
                  description: "turbidostat | chemostat | off" });
export("od_target", #{ unit: "OD", min: 0.0, max: 10.0, default: 0.5, writable: true,
                       label: "OD target", group: "Regulation", step: 0.05, precision: 3,
                       description: "OD set-point" });
option("chemostat_p1", #{ min: 0.0, max: 1.0, default: 0.0, label: "Chemostat pump 1 rate", group: "Regulation",
                          step: 0.01, precision: 3, description: "chemostat: pump1 rate" });
option("zigzag", #{ default: false, label: "Zigzag", group: "Zigzag",
                    description: "zigzag OD dithering and growth-rate estimation" });
option("zigzag_width", #{ min: 0.0, max: 1.0, default: 0.04, label: "Zigzag width", group: "Zigzag",
                          step: 0.01, precision: 3, description: "zigzag band half width" });
option("volume_ml", #{ unit: "ml", min: 1.0, max: 50.0, default: 20.0, label: "Culture volume", group: "Culture",
                       step: 1.0 });
option("stir_on", #{ default: true, label: "Stirring", group: "Stirring" });
option("stir_level", #{ min: 0.0, max: 1.0, default: 0.5, label: "Stirring level", group: "Stirring",
                        step: 0.1, precision: 2 });
option("min_mix_s", #{ unit: "s", min: 0.0, max: 600.0, default: 20.0, label: "Mixing time before a cycle",
                       group: "Stirring", advanced: true,
                       description: "minimum stirring between a pump-out and the next cycle" });
option("pump1_direction", #{ min: -1.0, max: 1.0, default: 1.0, label: "Pump 1 direction", group: "Pumps",
                             advanced: true, description: "+1 forward, -1 reverse" });
option("pump2_direction", #{ min: -1.0, max: 1.0, default: 1.0, label: "Pump 2 direction", group: "Pumps",
                             advanced: true, description: "+1 forward, -1 reverse" });

option("fp1_enabled", #{ default: false, label: "FP 1 enabled", group: "FP 1" });
option("fp1_led", #{ default: "LEDB", label: "FP 1 LED", group: "FP 1", choices: ["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LASER650"] });
option("fp1_base_band", #{ default: "CLEAR", label: "FP 1 base band", group: "FP 1", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp1_emit1_band", #{ default: "nm510", label: "FP 1 emission band 1", group: "FP 1", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp1_emit2_band", #{ default: "nm550", label: "FP 1 emission band 2", group: "FP 1", choices: ["OFF", "CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"],
                             description: "OFF: unused" });
option("fp1_gain", #{ min: 0, max: 10, default: 10, label: "FP 1 gain", group: "FP 1",
                       description: "AS7341 gain index 0..10 (10 = 512x)" });

option("fp2_enabled", #{ default: false, label: "FP 2 enabled", group: "FP 2" });
option("fp2_led", #{ default: "LEDD", label: "FP 2 LED", group: "FP 2", choices: ["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LASER650"] });
option("fp2_base_band", #{ default: "CLEAR", label: "FP 2 base band", group: "FP 2", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp2_emit1_band", #{ default: "nm583", label: "FP 2 emission band 1", group: "FP 2", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp2_emit2_band", #{ default: "nm620", label: "FP 2 emission band 2", group: "FP 2", choices: ["OFF", "CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"],
                             description: "OFF: unused" });
option("fp2_gain", #{ min: 0, max: 10, default: 10, label: "FP 2 gain", group: "FP 2",
                       description: "AS7341 gain index 0..10 (10 = 512x)" });

option("fp3_enabled", #{ default: false, label: "FP 3 enabled", group: "FP 3" });
option("fp3_led", #{ default: "LEDE", label: "FP 3 LED", group: "FP 3", choices: ["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LASER650"] });
option("fp3_base_band", #{ default: "CLEAR", label: "FP 3 base band", group: "FP 3", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp3_emit1_band", #{ default: "nm620", label: "FP 3 emission band 1", group: "FP 3", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp3_emit2_band", #{ default: "nm670", label: "FP 3 emission band 2", group: "FP 3", choices: ["OFF", "CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"],
                             description: "OFF: unused" });
option("fp3_gain", #{ min: 0, max: 10, default: 10, label: "FP 3 gain", group: "FP 3",
                       description: "AS7341 gain index 0..10 (10 = 512x)" });


export("od", #{ default: 0.0, unit: "OD", label: "OD", group: "Measurements", precision: 3,
                description: "last OD (mean of 4 readings)" });
export("growth_rate", #{ default: 2.0, unit: "1/h", label: "Growth rate", group: "Measurements", precision: 3,
                         description: "zigzag growth-rate estimate" });
export("fp1_base", #{ default: 0.0, label: "FP 1 base", group: "FP 1", precision: 1 });
export("fp1_emit1", #{ default: 0.0, label: "FP 1 emission 1", group: "FP 1", precision: 4 });
export("fp1_emit2", #{ default: 0.0, label: "FP 1 emission 2", group: "FP 1", precision: 4 });
export("fp2_base", #{ default: 0.0, label: "FP 2 base", group: "FP 2", precision: 1 });
export("fp2_emit1", #{ default: 0.0, label: "FP 2 emission 1", group: "FP 2", precision: 4 });
export("fp2_emit2", #{ default: 0.0, label: "FP 2 emission 2", group: "FP 2", precision: 4 });
export("fp3_base", #{ default: 0.0, label: "FP 3 base", group: "FP 3", precision: 1 });
export("fp3_emit1", #{ default: 0.0, label: "FP 3 emission 1", group: "FP 3", precision: 4 });
export("fp3_emit2", #{ default: 0.0, label: "FP 3 emission 2", group: "FP 3", precision: 4 });
export("cycles", #{ default: 0, label: "Cycles", group: "Measurements", advanced: true,
                    description: "number of the current cycle (set after the measurement)" });

persist.cycles = 0;
persist.integral = 0.0;
persist.integral2 = 0.0;
persist.last_od = 0.0;
persist.have_last = false;
persist.p1_hist = [];            // signed pump1 rates of the last 10 cycles, oldest first
persist.zz_target = 0.0;
persist.zz_switch = 0;
persist.zz_on = false;          // zigzag was on at the last regulation step
state.started = 0;             // number of the cycle in progress
state.ev_dt = 0.0;             // time since the previous cycle's start (0: unknown)
state.ev_dt_reliable = false;
state.start_t = -1.0;          // when the running / last cycle started (-1: none yet)
state.dt_ok = true;            // no tick with an unreliable dt since start_t
state.measuring = false;       // the running cycle's measurement has been started
state.cycle_ended = 0.0;       // expected end of the running cycle (0: ended)
state.mixed_since = -1.0e9;    // when stirring resumed after the last pump-out
state.delay_warned = false;    // the due cycle's delay was logged

// ---------------------------------------------------------------------------
// Pure algorithm functions (legacy Zigzag / RegulateOD)
// ---------------------------------------------------------------------------

// i: #{ cycles, od, centre, last (float or ()), zig, target, sw, growth,
//       rate_dt (seconds between the two OD readings, or () to skip the estimate) }
// -> #{ od_target, target, sw, growth }
fn zigzag_step(i) {
    let centre = i.centre;
    let current = i.od;
    let zig = i.zig;
    let last = if i.last == () { current } else { i.last };
    let target = i.target;
    let sw = i.sw;
    if current < centre - zig && last < centre {
        if target != 5.0 { sw = i.cycles; }
        target = 5.0;                         // an excessively high OD value
    } else if current > centre + zig && last > centre + zig {
        target = centre - zig * 1.5;
        sw = i.cycles;
    }
    let growth = i.growth;
    let since = i.cycles - sw;
    if i.cycles > 6 && since > 5 && current > 0.0 && last > 0.0 && target == 5.0
       && i.rate_dt != () && i.rate_dt > 0.0 {
        let d = (current.ln() - last.ln()) * 3600.0 / i.rate_dt;   // 1/h
        growth = growth * 0.95 + d * 0.05;   // online estimator, learning rate 0.05
    }
    #{ od_target: target, target: target, sw: sw, growth: growth }
}

// i: #{ cycles, od, od_target, volume, dt (s since previous cycle, or ()),
//       od_prev (float or ()), integral, integral2, p1_hist, chemostat,
//       chemostat_p1, zigzag, zig, zz_target, zz_switch, growth, rate_dt,
//       dir1, dir2 }
// -> #{ p1, p2 (signed, direction applied), integral, integral2, zz_target,
//       zz_switch, growth, od_target (unchanged: the zigzag swap is undone),
//       warning (string or ()) }
fn regulate_od(i) {
    let o = #{ p1: 0.0, p2: 0.0, integral: i.integral, integral2: i.integral2,
               zz_target: i.zz_target, zz_switch: i.zz_switch, growth: i.growth,
               od_target: i.od_target, warning: () };
    let target = i.od_target;
    if i.zigzag {
        let z = zigzag_step(#{ cycles: i.cycles, od: i.od, centre: i.od_target,
                               last: i.od_prev, zig: i.zig, target: i.zz_target,
                               sw: i.zz_switch, growth: i.growth,
                               rate_dt: i.rate_dt });
        target = z.od_target;
        o.zz_target = z.target;
        o.zz_switch = z.sw;
        o.growth = z.growth;
    }
    if target <= 0.0 { target = 0.000001; }
    let od = i.od;
    let p1 = 0.0;
    if i.volume <= 0.0 {
        o.warning = "volume must be > 0: pump1 left at 0";
    } else if i.cycles < 3 {
        p1 = 0.0;                              // in the first few cycles: no pumping
    } else if i.dt == () || i.od_prev == () {
        p1 = 0.0;
        o.warning = "time since the previous measurement unknown: pump1 left at 0";
    } else {
        let percent_per_min = 4.0 * 60.0 / i.volume;   // pump rate -> rate of OD reduction
        let minutes = i.dt / 60.0;
        let growth = 0.0;
        if od > 0.0 && minutes != 0.0 {
            growth = (target / od).ln() / minutes;
        }
        p1 = -1.0 * growth / percent_per_min;
        let err = od - target;
        let d = od - i.od_prev;
        // Integrator 1: short-term, overcomes a poorly sealed input pump.
        let int1 = i.integral;
        if err < 0.01 {
            int1 = 0.0;
        } else if d.abs() < 0.05 && err > 0.025 {
            int1 += 0.1 * err;
        }
        o.integral = int1;
        // Integrator 2.
        let int2 = i.integral2;
        if err.abs() > 0.1 && d.abs() < 0.05 {
            int2 = 0.0;
        } else if d.abs() < 0.1 {
            int2 += 0.01 * err;
            p1 *= 0.7;                       // smaller proportional gain near the set-point
        }
        o.integral2 = int2;
        p1 += int1 + int2;
        if d > 0.04 { p1 = 0.0; }            // noisy jump in OD
    }
    if p1 > 0.02 {
        p1 = 0.02;
    } else if p1 < 0.0 {
        p1 = 0.0;
    }
    if i.chemostat { p1 = i.chemostat_p1; }

    let p1s = p1 * i.dir1;
    let p2s = (p1 * 4.0 + 0.07) * i.dir2;
    if i.cycles % 5 == 1 { p2s = 0.25 * i.dir2; }      // big output pump to keep the tubes clear
    if i.cycles > 15 {
        // Nothing added recently: no need for pump2. (Legacy: record[-10..-2].)
        let h = i.p1_hist;
        let pp = p1s.abs();
        let from = if h.len() > 10 { h.len() - 10 } else { 0 };
        let to = h.len() - 1;                  // the most recent record is excluded
        let k = from;
        while k < to {
            pp += h[k].abs();
            k += 1;
        }
        if pp == 0.0 {
            p1s = 0.0;
            p2s = 0.0;
        }
    }
    o.p1 = p1s;
    o.p2 = clamp(p2s, -1.0, 1.0);
    o
}

// ---------------------------------------------------------------------------
// The cycle
// ---------------------------------------------------------------------------

// The request for one FP measurement (legacy MeasureFP for FP<k>).
fn fp_request(k) {
    let p = "fp" + k + "_";
    let e2 = cycle[p + "emit2_band"];
    let bands = [cycle[p + "base_band"], cycle[p + "emit1_band"]];
    if e2 != "OFF" { bands.push(e2); }
    #{ led: cycle[p + "led"], bands: bands, gain: cycle[p + "gain"] }
}

// Exports the result `m` of FP<k>.
fn export_fp(k, m) {
    let p = "fp" + k + "_";
    cycle[p + "base"] = m.base;
    cycle[p + "emit1"] = m.emit[0];
    cycle[p + "emit2"] = if m.emit.len() > 1 { m.emit[1] } else { 0.0 };   // emit2_band "OFF"
}

fn restore_stir() {
    if cycle.stir_on { hw.stir.level = cycle.stir_level; } else { hw.stir.level = 0.0; }
}

// Regulation step of one cycle (legacy RegulateOD): applies the script's
// state and returns the new pump rates #{ p1, p2 }.
fn regulate_step(n, od) {
    // Time since the previous cycle: unknown on the first run, after an
    // unconfirmed-clock resume, or after a long gap -> no regulation step.
    let dt = state.ev_dt;
    if !persist.have_last || !state.ev_dt_reliable || dt <= 0.0 || dt > 3.0 * PERIOD { dt = (); }
    let od_prev = ();
    if persist.have_last { od_prev = persist.last_od; }
    let mode = cycle.mode;
    let i = #{ cycles: n, od: od, od_target: cycle.od_target, volume: cycle.volume_ml,
               dt: dt, od_prev: od_prev, rate_dt: dt };
    i.integral = persist.integral;
    i.integral2 = persist.integral2;
    i.p1_hist = persist.p1_hist;
    i.chemostat = mode == "chemostat";
    i.chemostat_p1 = cycle.chemostat_p1;
    // Legacy (app.py SetOutputOn, item 'Zigzag'): switching zigzag on sets
    // its target to 5.0 and the switch point to the current cycle count.
    if cycle.zigzag && !persist.zz_on {
        persist.zz_target = 5.0;
        persist.zz_switch = persist.cycles;
    }
    persist.zz_on = cycle.zigzag;
    i.zigzag = cycle.zigzag;
    i.zig = cycle.zigzag_width;
    i.zz_target = persist.zz_target;
    i.zz_switch = persist.zz_switch;
    i.growth = cycle.growth_rate;
    i.dir1 = cycle.pump1_direction;
    i.dir2 = cycle.pump2_direction;
    let r = regulate_od(i);
    if r.warning != () { log_warn(r.warning); }
    persist.integral = r.integral;
    persist.integral2 = r.integral2;
    persist.zz_target = r.zz_target;
    persist.zz_switch = r.zz_switch;
    cycle.growth_rate = r.growth;
    #{ p1: r.p1, p2: r.p2 }
}

// The FP<k> fields of the sample record (zeros while FP<k> is disabled).
// Returns `row` with FP<k>'s fields (Rhai passes arguments by value: a
// change to `row` in here alone would be lost).
fn add_fp_fields(row, k) {
    let p = "fp" + k + "_";
    let on = cycle[p + "enabled"];
    for s in ["base", "emit1", "emit2"] {
        row[p + s] = 0.0;
        if on { row[p + s] = cycle[p + s]; }
    }
    row
}

// The cycle's sample record (legacy record lists / CSV row).
fn record_cycle(od, p1, p2) {
    let row = #{ od: od, od_target: cycle.od_target, pump1: p1, pump2: p2 };
    row.growth_rate = 0.0;
    if cycle.zigzag && cycle.mode != "off" { row.growth_rate = cycle.growth_rate; }
    for k in 1..4 { row = add_fp_fields(row, k); }
    record(row);
}

fn handle_tick(info) {
    if !info.dt_reliable { state.dt_ok = false; }   // a resume with an unknown gap
    // The current time, not `info.scheduled`: after a pause or outage the first tick runs once
    // with its old due time, and a cycle started with that would have `cycle_ended` already in
    // the past and start twice. (Ticks run at most a little late, so the 5 s grid is unaffected.)
    let t = now();
    if state.start_t >= 0.0 && t - state.start_t < PERIOD - TICK_S / 2.0 { return; }   // not due
    let why = "";
    if t < state.cycle_ended {
        why = "the previous cycle has not ended (pump2 still running)";
    } else if cycle.stir_on && t - state.mixed_since < cycle.min_mix_s {
        why = "the culture has not been stirred for min_mix_s since the pump-out";
    }
    if why != "" {
        if !state.delay_warned {             // once per cycle
            log_warn("cycle " + (persist.cycles + 1) + " delayed: " + why);
            state.delay_warned = true;
        }
        return;
    }
    start_cycle(t);
}

fn check_calibrated(info) {
    if !od_calibration.calibrated {
        throw "OD not calibrated in this experiment: run the calibration first";
    }
}

// The legacy OD formula: r = log10(zero / raw), od = b r + a r^2 (raw <= 0.001
// -> 0). Pure.
// i: #{ raw, zero, a, b } -> od
fn od_from_raw(i) {
    if i.raw.abs() <= 0.001 || i.zero <= 0.0 { return 0.0; }
    let r = (i.zero / i.raw).ln() / 2.302585092994046;
    i.b * r + i.a * r * r
}

// The OD of a measurement: the ODs of the single readings, averaged (legacy
// `runExperiment` converts each of the 4 readings and averages the ODs; the OD
// of the mean raw reading would differ, the formula being non-linear).
// `od` is the device namespace here (no local of that name in this function).
fn od_of_readings(readings) {
    let zero = od_calibration.zero;
    let a = hw.od.cal_a;
    let b = hw.od.cal_b;
    let sum = 0.0;
    for r in readings {
        sum += od_from_raw(#{ raw: r, zero: zero, a: a, b: b });
    }
    sum / readings.len()
}

fn start_cycle(t) {
    hw.stir.level = 0.0;
    state.started = persist.cycles + 1;        // this cycle's number (legacy: incremented first)
    state.ev_dt = 0.0;
    if state.start_t >= 0.0 { state.ev_dt = t - state.start_t; }
    state.ev_dt_reliable = state.dt_ok;
    state.dt_ok = true;
    state.delay_warned = false;
    state.start_t = t;
    state.measuring = false;
    state.cycle_ended = t + SETTLE_S + MEASURE_MAX_S + END_SLACK_S;
    emit("started");
    on(after(SETTLE_S), "handle_settled");   // let the liquid settle
}

fn handle_settled(info) {
    // After a pause or an outage, the tick may start a new cycle before the
    // interrupted one's handle_settled runs: that one is out of date.
    if now() < state.start_t + SETTLE_S - 0.5 { return; }
    let fp = #{};
    for k in 1..4 {
        if cycle["fp" + k + "_enabled"] { fp["fp" + k] = fp_request(k); }
    }
    // (The temperatures refresh hw.temp.*, which is recorded with every sample.)
    measure(#{ od: 4, temperatures: true, fp: fp }, "handle_measured");
    state.measuring = true;
}

fn handle_measured(info, result) {
    if !state.measuring { return; }        // the measurement of a cycle that was given up
    state.measuring = false;
    let n = state.started;
    if info.error != () {
        log_error("cycle " + n + ": measurement failed, pump1 stopped: " + info.error);
        hw.pump1.rate = 0.0;
        restore_stir();
        state.cycle_ended = 0.0;
        return;
    }
    for k in 1..4 {
        if ("fp" + k) in result.fp { export_fp(k, result.fp["fp" + k]); }
    }
    let od = od_of_readings(result.od);
    cycle.od = od;

    let p1 = 0.0;
    let p2 = 0.0;
    let mode = cycle.mode;
    if mode == "turbidostat" || mode == "chemostat" {
        let r = regulate_step(n, od);
        p1 = r.p1;
        p2 = r.p2;
    } else if mode != "off" {
        log_warn("cycle.mode must be turbidostat, chemostat or off; treated as off");
    }
    hw.pump1.rate = p1;                         // slow PWM, continuous (legacy)
    hw.pump2.rate = 0.0;                        // pump2: one timed run per cycle
    persist.p1_hist.push(p1);
    if persist.p1_hist.len() > 10 { persist.p1_hist.remove(0); }

    cycle.cycles = n;
    record_cycle(od, p1, p2);
    persist.last_od = od;
    persist.have_last = true;
    persist.cycles = n;

    emit("measured");                        // light, custom programs
    // Pump out (no stirring meanwhile); the HAL reports the end.
    let t2 = hw.pump2.period * p2.abs();
    if t2 > 0.0 {
        let dir = 1;
        if p2 < 0.0 { dir = -1; }
        pump_run("pump2", t2, #{ dir: dir, done: "pumpout_done" });
        state.cycle_ended = now() + t2 + 0.5 + END_SLACK_S;
    } else {
        on(after(0.5), "handle_pumped_out");
        state.cycle_ended = now() + 0.5 + END_SLACK_S;
    }
}

fn handle_pumpout_done(info) {
    on(after(0.5), "handle_pumped_out");     // legacy +0.5 s before stirring again
}

fn handle_pumped_out(info) {
    emit("pumped_out");
    if state.started == persist.cycles {       // (not a newer cycle's settle)
        restore_stir();
        state.mixed_since = now();
        state.cycle_ended = 0.0;
    }
}
