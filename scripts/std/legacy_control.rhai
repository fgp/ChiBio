// std/legacy_control.rhai -- the legacy control software in one script: thermostat,
// experiment cycle, turbidostat, chemostat, zigzag and light, replicating `app.py`
// (branch `legacy`; cited as "app.py:NNN") as exactly as scripts allow.
//
// Activating the script is the legacy "Experiment start"; deactivating it is
// "Experiment stop". It is an ALTERNATIVE to `thermostat`, `cycle`, `od_calibration` and
// `light` (same resources: they cannot be active together) and needs no other script. The legacy
// switches are options: thermostat_on, od_on, chemostat_on (works only with od_on, as in
// legacy), zigzag_on, light_on.
//
// What triggers what, as in legacy. Legacy runs threads that sleep and then start
// themselves again. A handler cannot sleep, and its writes take effect only when it
// returns, so every `time.sleep` ends a handler, which names its successor with
// `on(after(..), "handle_..")` (`go_on`).
//
//   activation -> handle_start            (ExperimentStartStop, app.py:2107)
//     -> handle_thermostat  (at once)     Thermostat, app.py:839: reads the temperature
//          -> handle_temperatures         when it has been read: control step
//          -> handle_thermostat           30 s later
//     -> start_cycle        (at once)     runExperiment, app.py:2152: stirrer off
//          -> handle_settled              after 5 s: measures
//          -> handle_measured             when measured: RegulateOD, which
//                                         restarts both pumps; light on; emits `measured`
//                                         (legacy starts the custom program here)
//          -> handle_pumped_out           after pump 2's on-time + 0.5 s: stirrer on
//          -> handle_cycle_due            60 s after the cycle's start, or when the
//                                         stirrer has spun up if that is later:
//                                         light off, start_cycle
//   a switch of the UI -> handle_tick     polled every 5 s; it also restarts a chain that
//                                         lost a link (a failed run, a restart)
//
// Legacy's `threadCount` check (a superseded thread ends itself) is the due time in
// `state`: a one-shot that is not the expected one does nothing.
//
// Pumps (`PumpModulation`, app.py:766): |target| x 63 s on, repeated every 63 s, and
// RESTARTED by every regulation step (app.py:2051-2052), so normally one run per 60 s
// cycle, right after the regulation step. `hw.pumpN.rate` has these semantics except for the
// restart: an unchanged rate just goes on. There is no "restart" command, so `set_pumps`
// changes the period by 1 us each time, which restarts it.
//
// Legacy quirks kept (beyond the control laws):
//   * The growth term uses the time between the PREVIOUS two cycle starts: the current
//     cycle is appended to `time.record` only after the regulation (app.py:1988, 2228).
//   * Pump 2's target is not clamped (4 x p1 + 0.07 can exceed 1): the pump then runs
//     continuously, and the cycle waits target x 63 s, without stirring (app.py:2217).
//   * A late cycle starts the next one right after the stirrer's spin-up.
//   * The thermostat's feed-forward uses the external temperature of the last cycle, and
//     is 0 before the first (app.py:859).
//   * A failed OD measurement counts as a raw reading of 1 (OD about 14), a failed FP
//     measurement as base 1 and emission 0 (app.py:1090-1095).
//   * The zigzag growth rate assumes 60 cycles per hour (app.py:2091).
//   * Experiment counters and integrals survive switching off and on.
//   * OD zero 65000 until calibrated. Calibrate: with the medium of known OD in the vial,
//     wait for a cycle, then write that OD to `calibrate_od` (CalibrateOD, app.py:1543).
//
// Deviations that remain, and why:
//   * A change of a switch takes effect within 5 s (legacy: at once): there is no event
//     for a changed option. od_target, chemostat_p1 etc. take effect where legacy
//     reads them, at the next regulation step.
//   * A change of the stirring level while stirring has no spin-up kick (the HAL's).
//   * No usable IR reading: heater off (legacy: 10 retries, then it ended the program, which
//     powers every reactor off).
//   * Legacy crashes do not: volume >= 1, od_target >= 0, `od_zero` = 0 reads as OD 0,
//     fewer than 10 `pastpumping` records sum what exists.
//   * Pumps 1 and 2, the LEDs and the laser are owned: no manual use while active.
//     Manual control of pumps 3 and 4 and the UV works.
//   * Custom programs are not included (they are separate scripts, for `cycle`).

describe(#{ title: "Legacy control",
            description: "The legacy Chi.Bio software: thermostat, measurement cycle, turbidostat / chemostat, zigzag, light. Use instead of Thermostat, Cycle and Light." });
own(["heater", "stir", "pump1", "pump2", "laser",
     "led_a", "led_b", "led_c", "led_d", "led_e", "led_f", "led_g", "led_h", "led_i", "led_v"]);

const CYCLE_S = 60.0;         // Experiment.cycleTime
const PUMP_PERIOD_S = 63.0;   // cycleTime * 1.05 (app.py:785)
const SETTLE_S = 5.0;         // app.py:2172
const THERMOSTAT_S = 30.0;    // Thermostat.cycleTime
const LOST_S = 120.0;         // a step this late is lost: the tick restarts the chain

on(after(0.0), "handle_start");
on(every(5.0), "handle_tick");

// ---- options and set-points (the controls of the legacy UI) ----

option("thermostat_on", #{ default: true, label: "Thermostat", group: "Temperature" });
export("thermostat_target", #{ unit: "°C", min: 0.0, max: 50.0, default: 37.0, writable: true, record: true,
                               role: "temperature_setpoint", label: "Target temperature", group: "Temperature",
                               step: 0.5, precision: 1 });

option("od_on", #{ default: false, label: "OD regulation", group: "Regulation",
                   description: "turbidostat, or chemostat if that is on too; off: pumps off" });
export("od_target", #{ unit: "OD", min: 0.0, max: 10.0, default: 0.5, writable: true, label: "OD target",
                       group: "Regulation", step: 0.05, precision: 3 });
option("volume", #{ unit: "ml", min: 1.0, max: 50.0, default: 20.0, label: "Culture volume", group: "Regulation", step: 1.0 });
option("chemostat_on", #{ default: false, label: "Chemostat", group: "Regulation",
                          description: "pump 1 at a fixed rate; needs OD regulation on" });
option("chemostat_p1", #{ min: 0.0, max: 1.0, default: 0.0, label: "Chemostat pump 1 rate", group: "Regulation",
                          step: 0.01, precision: 3 });
option("pump1_direction", #{ default: 1, choices: [1, -1], label: "Pump 1 direction", group: "Regulation", advanced: true });
option("pump2_direction", #{ default: 1, choices: [1, -1], label: "Pump 2 direction", group: "Regulation", advanced: true });

option("zigzag_on", #{ default: false, label: "Zigzag", group: "Zigzag",
                       description: "dither the OD and estimate the growth rate" });
option("zigzag_width", #{ min: 0.0, max: 1.0, default: 0.04, label: "Zigzag width", group: "Zigzag", step: 0.01, precision: 3 });

option("stir_level", #{ min: 0.0, max: 1.0, default: 0.5, label: "Stirring level", group: "Stirring", step: 0.1, precision: 2 });

export("od_zero", #{ min: 0.0, max: 100000.0, default: 65000.0, writable: true, label: "OD zero (raw)", group: "OD calibration",
                     precision: 0, description: "raw reading at OD 0" });
export("calibrate_od", #{ unit: "OD", min: -1.0, max: 100.0, default: -1.0, writable: true, persist: false,
                          label: "Calibrate: OD now in the vial", group: "OD calibration", precision: 3,
                          description: "write the OD of the vial's content: od_zero is set from the last reading (then back to -1)" });

option("light_on", #{ default: false, label: "Light", group: "Light",
                      description: "on from the measurement to the end of the cycle" });
option("light_led", #{ default: "LEDD", label: "LED", group: "Light",
                       choices: ["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LEDH", "LEDI", "LEDV", "LASER650"] });
option("light_level", #{ min: 0.0, max: 1.0, default: 0.1, label: "Intensity", group: "Light", step: 0.05, precision: 2 });

option("fp1_on", #{ default: false, label: "FP 1", group: "FP 1" });
option("fp1_led", #{ default: "LEDB", label: "Excitation", group: "FP 1", choices: ["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LEDH", "LEDI", "LASER650"] });
option("fp1_level", #{ min: 0.0, max: 1.0, default: 0.1, label: "Excitation intensity", group: "FP 1", advanced: true,
                       description: "legacy: the LED's own level, 0.1 (laser: 0.5)" });
option("fp1_base_band", #{ default: "CLEAR", label: "Base band", group: "FP 1", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp1_emit1_band", #{ default: "nm510", label: "Emission band 1", group: "FP 1", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp1_emit2_band", #{ default: "nm550", label: "Emission band 2", group: "FP 1", choices: ["OFF", "CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp1_gain", #{ min: 0, max: 10, default: 10, label: "Gain", group: "FP 1" });

option("fp2_on", #{ default: false, label: "FP 2", group: "FP 2" });
option("fp2_led", #{ default: "LEDD", label: "Excitation", group: "FP 2", choices: ["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LEDH", "LEDI", "LASER650"] });
option("fp2_level", #{ min: 0.0, max: 1.0, default: 0.1, label: "Excitation intensity", group: "FP 2", advanced: true,
                       description: "legacy: the LED's own level, 0.1 (laser: 0.5)" });
option("fp2_base_band", #{ default: "CLEAR", label: "Base band", group: "FP 2", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp2_emit1_band", #{ default: "nm583", label: "Emission band 1", group: "FP 2", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp2_emit2_band", #{ default: "nm620", label: "Emission band 2", group: "FP 2", choices: ["OFF", "CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp2_gain", #{ min: 0, max: 10, default: 10, label: "Gain", group: "FP 2" });

option("fp3_on", #{ default: false, label: "FP 3", group: "FP 3" });
option("fp3_led", #{ default: "LEDE", label: "Excitation", group: "FP 3", choices: ["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LEDH", "LEDI", "LASER650"] });
option("fp3_level", #{ min: 0.0, max: 1.0, default: 0.1, label: "Excitation intensity", group: "FP 3", advanced: true,
                       description: "legacy: the LED's own level, 0.1 (laser: 0.5)" });
option("fp3_base_band", #{ default: "CLEAR", label: "Base band", group: "FP 3", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp3_emit1_band", #{ default: "nm620", label: "Emission band 1", group: "FP 3", choices: ["CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp3_emit2_band", #{ default: "nm670", label: "Emission band 2", group: "FP 3", choices: ["OFF", "CLEAR", "nm410", "nm440", "nm470", "nm510", "nm550", "nm583", "nm620", "nm670", "NIR"] });
option("fp3_gain", #{ min: 0, max: 10, default: 10, label: "Gain", group: "FP 3" });

// ---- results ----

export("od", #{ default: 0.0, unit: "OD", label: "OD", group: "Measurements", precision: 3 });
export("od_raw", #{ default: 65000.0, label: "OD raw reading", group: "Measurements", precision: 0 });
export("growth_rate", #{ default: 2.0, unit: "1/h", label: "Growth rate", group: "Measurements", precision: 3,
                         description: "zigzag estimate" });
export("cycles", #{ default: 0, label: "Cycles", group: "Measurements" });
export("fp1_base", #{ default: 0.0, label: "FP 1 base", group: "FP 1", precision: 1 });
export("fp1_emit1", #{ default: 0.0, label: "FP 1 emission 1", group: "FP 1", precision: 4 });
export("fp1_emit2", #{ default: 0.0, label: "FP 1 emission 2", group: "FP 1", precision: 4 });
export("fp2_base", #{ default: 0.0, label: "FP 2 base", group: "FP 2", precision: 1 });
export("fp2_emit1", #{ default: 0.0, label: "FP 2 emission 1", group: "FP 2", precision: 4 });
export("fp2_emit2", #{ default: 0.0, label: "FP 2 emission 2", group: "FP 2", precision: 4 });
export("fp3_base", #{ default: 0.0, label: "FP 3 base", group: "FP 3", precision: 1 });
export("fp3_emit1", #{ default: 0.0, label: "FP 3 emission 1", group: "FP 3", precision: 4 });
export("fp3_emit2", #{ default: 0.0, label: "FP 3 emission 2", group: "FP 3", precision: 4 });

// ---- private memory: `persist` is what legacy kept in sysData across a stop and start ----

persist.thermostat_integral = 0.0;   // Thermostat.Integral
persist.thermostat_last = -1.0;      // Thermostat.last
persist.external = 0.0;              // ThermometerExternal.current
persist.cycles = 0;                  // Experiment.cycles: completed measurements
persist.od_record = [];              // OD.record: the last entry
persist.time_record = [];            // time.record: the last two cycle starts
persist.pump1_record = [];           // Pump1.record: the last 10 entries
persist.od_integral = 0.0;           // OD.Integral
persist.od_integral2 = 0.0;          // OD.Integral2
persist.zigzag_target = 0.0;         // Zigzag.target
persist.zigzag_switch = 0;           // Zigzag.SwitchPoint
persist.zigzag_was_on = false;       // the switch when last looked at

state.step = "";               // the handler that continues the cycle
state.due = 0.0;               // when it is due
state.thermostat_due = 0.0;    // when the thermostat's next step is due
state.cycle = 0;               // number of the cycle in progress
state.cycle_start = 0.0;
state.od_was_on = false;       // the switches when last looked at
state.thermostat_was_on = false;
state.thermostat_reading = false;    // a reading has been started and has not arrived yet
state.light = "";              // the light that is on now

// ---------------------------------------------------------------------------
// Thermostat
// ---------------------------------------------------------------------------

fn handle_thermostat(info) {
    if now() >= state.thermostat_due - 0.05 { run_thermostat(); }   // else: superseded
}

// The head of legacy `Thermostat` (app.py:845-852): switched off: heater off, the chain
// ends; else read the temperature.
fn run_thermostat() {
    if legacy_control.thermostat_on {
        if state.thermostat_reading { hw.heater.duty = 0.0; }    // the last reading was lost
        state.thermostat_reading = true;
        state.thermostat_due = now() + THERMOSTAT_S;
        measure(#{ temperatures: true }, "handle_temperatures");
    } else {
        hw.heater.duty = 0.0;
        state.thermostat_reading = false;
    }
    state.thermostat_was_on = legacy_control.thermostat_on;
}

// Control step, and again in 30 s (app.py:906-915).
fn handle_temperatures(info, result) {
    if !state.thermostat_reading { return; }    // switched off in the meantime
    state.thermostat_reading = false;
    let current = ();
    if info.error == () {
        current = result.temperatures.ir;
    } else {
        log_warn(`reading the temperatures failed: ${info.error}`);
    }
    thermostat_step(current);
    state.thermostat_due = now() + THERMOSTAT_S;
    on(after(THERMOSTAT_S), "handle_thermostat");
}

// One control step: app.py:855-904. `current`: the IR temperature.
fn thermostat_step(current) {
    if current == () {
        hw.heater.duty = 0.0;     // not in legacy, see the header
        return;
    }
    let target = legacy_control.thermostat_target;

    // Feed-forward for the cooling by incoming medium. app.py:858-865; hw.pump1.rate is
    // Pump1.target * Pump1.ON * OD.ON (0 while the regulation is off).
    let mpc = 0.0;
    if persist.external > 0.0 {
        mpc = 2.5 * (current - persist.external) * hw.pump1.rate;
    }

    // PI controller, app.py:868-885.
    let e = target - current;
    let i = persist.thermostat_integral;
    let p = 0.0;
    if e.abs() < 2.0 {
        i += 0.0005 * THERMOSTAT_S * e;
        p = 0.25 * e;
    } else {
        p = 0.5 * e;
    }
    if (target - persist.thermostat_last).abs() > 2.0 {
        i = 0.0;                              // reset on a jump of the set-point
    } else {
        i = clamp(i, 0.0, 1.0);
    }
    persist.thermostat_integral = i;
    persist.thermostat_last = target;

    hw.heater.duty = clamp(p + i + mpc, 0.0, 1.0);   // app.py:887-904
}

// ---------------------------------------------------------------------------
// The switches of the legacy UI
// ---------------------------------------------------------------------------

fn handle_tick(info) {
    // Thermostat switched: a control step at once, or heater off (SetOutput, app.py:685).
    if legacy_control.thermostat_on != state.thermostat_was_on
       || (legacy_control.thermostat_on && now() > state.thermostat_due + THERMOSTAT_S) {
        run_thermostat();
    }
    apply_switches();
    // Stirring level changed while stirring (SetOutputTarget, app.py:623).
    if state.step == "handle_cycle_due" && hw.stir.level != legacy_control.stir_level {
        hw.stir.level = legacy_control.stir_level;
    }
    // The cycle's chain was lost.
    if now() > state.due + LOST_S { start_cycle(); }
}

// What legacy does when a switch is operated (SetOutput, SetLightActuation, CalibrateOD).
fn apply_switches() {
    // OD regulation switched: pumps off, app.py:699.
    if legacy_control.od_on != state.od_was_on {
        set_pumps(0.0, 0.0);
        state.od_was_on = legacy_control.od_on;
    }
    // Zigzag switched (on or off), app.py:702.
    if legacy_control.zigzag_on != persist.zigzag_was_on {
        persist.zigzag_target = 5.0;
        persist.zigzag_switch = max(persist.cycles, state.cycle);
        persist.zigzag_was_on = legacy_control.zigzag_on;
    }
    // Light switched off, app.py:1327.
    if !legacy_control.light_on { light_off(); }
    // OD calibration requested, app.py:1555-1572.
    if legacy_control.calibrate_od >= 0.0 {
        let h = hw.od.cal_b / (2.0 * hw.od.cal_a);
        let r = (legacy_control.calibrate_od / hw.od.cal_a + h * h).sqrt() - h;
        legacy_control.od_zero = clamp((10.0 ** r) * legacy_control.od_raw, 0.0, 100000.0);
        legacy_control.calibrate_od = -1.0;
    }
}

// Sets (and restarts, see the header) the slow PWM of both pumps.
fn set_pumps(p1, p2) {
    let period = if hw.pump1.period == PUMP_PERIOD_S { PUMP_PERIOD_S + 0.000001 } else { PUMP_PERIOD_S };
    hw.pump1.period = period;
    hw.pump2.period = period;
    hw.pump1.rate = clamp(p1, -1.0, 1.0);
    hw.pump2.rate = clamp(p2, -1.0, 1.0);    // above 1: on continuously, as in legacy
}

fn light_on() {
    state.light = legacy_control.light_led;
    set_light(state.light, legacy_control.light_level);
}

fn light_off() {
    if state.light != "" { set_light(state.light, 0.0); }
    state.light = "";
}

fn set_light(led, level) {
    switch led {
        "LEDA" => { hw.led_a.level = level },
        "LEDB" => { hw.led_b.level = level },
        "LEDC" => { hw.led_c.level = level },
        "LEDD" => { hw.led_d.level = level },
        "LEDE" => { hw.led_e.level = level },
        "LEDF" => { hw.led_f.level = level },
        "LEDG" => { hw.led_g.level = level },
        "LEDH" => { hw.led_h.level = level },
        "LEDI" => { hw.led_i.level = level },
        "LEDV" => { hw.led_v.level = level },
        "LASER650" => { hw.laser.level = level }
    }
}

// ---------------------------------------------------------------------------
// The experiment cycle: legacy `runExperiment`, app.py:2152-2307
// ---------------------------------------------------------------------------

// Experiment start: thermostat and cycle, app.py:2132-2135.
fn handle_start(info) {
    run_thermostat();
    start_cycle();
}

// Continue the cycle in `handler`, `delay` seconds from now.
fn go_on(delay, handler) {
    state.step = handler;
    state.due = now() + delay;
    on(after(delay), handler);
}

// Whether a run of `handler` is the step that is due, and not a leftover of a chain that
// was given up (possible after a long pause).
fn is_due(handler) {
    state.step == handler && now() >= state.due - 0.05
}

// app.py:2166-2172 (and the end of the previous cycle: light off, app.py:2293).
fn start_cycle() {
    light_off();
    hw.stir.level = 0.0;
    state.cycle = persist.cycles + 1;
    state.cycle_start = now();
    emit("started");
    go_on(SETTLE_S, "handle_settled");
}

fn handle_settled(info) {
    if !is_due("handle_settled") { return; }
    // Measure: OD, temperatures, FP. app.py:2181-2193.
    let fp = #{};
    for k in 1..4 {
        if legacy_control["fp" + k + "_on"] { fp["fp" + k] = fp_request(k); }
    }
    measure(#{ od: 4, temperatures: true, fp: fp }, "handle_measured");
    state.step = "handle_measured";
    state.due = now();
}

fn handle_measured(info, result) {
    if !is_due("handle_measured") { return; }
    let n = state.cycle;
    if info.error != () { log_warn(`measurement failed: ${info.error}`); }
    let readings = result.od;
    if readings == () { readings = [1.0, 1.0, 1.0, 1.0]; }    // legacy's value of a failed reading
    let od_now = mean_od(readings);
    let t = result.temperatures;
    if t != () && t.external != () { persist.external = t.external; }

    legacy_control.od = od_now;
    legacy_control.od_raw = readings[3];
    for k in 1..4 {
        let fp = "fp" + k;
        if fp in result.fp { export_fp(fp, result.fp[fp]); }
    }
    apply_switches();                         // a switch operated since the last tick

    // Regulate, app.py:2217. With the regulation off the pumps stay off.
    let pumps = #{ p1: 0.0, p2: 0.0 };
    if legacy_control.od_on {
        pumps = regulate(n, od_now);
        set_pumps(pumps.p1, pumps.p2);
    }
    if legacy_control.light_on { light_on(); }    // LightActuation, app.py:2219

    // The records of this cycle, app.py:2238-2270.
    persist.cycles = n;
    legacy_control.cycles = n;
    persist.od_record = [od_now];
    persist.time_record.push(state.cycle_start);
    if persist.time_record.len() > 2 { persist.time_record.remove(0); }
    persist.pump1_record.push(pumps.p1);
    if persist.pump1_record.len() > 10 { persist.pump1_record.remove(0); }
    record_cycle(od_now, pumps);

    emit("measured");
    // No stirring while pump 2 pumps out, app.py:2227-2228.
    go_on(PUMP_PERIOD_S * pumps.p2.abs() + 0.5, "handle_pumped_out");
}

fn handle_pumped_out(info) {
    if !is_due("handle_pumped_out") { return; }
    let level = legacy_control.stir_level;
    hw.stir.level = level;
    emit("pumped_out");

    // Legacy waits for the spin-up sequence (SetOutput, app.py:670-682), then until the
    // cycle time is over (app.py:2284-2292).
    let spin_up = 0.0;
    if level > 0.0 { spin_up = 1.5; }
    if level > 0.4 { spin_up += 0.75; }
    if level > 0.8 { spin_up += 0.75; }
    go_on(max(spin_up, state.cycle_start + CYCLE_S - now()), "handle_cycle_due");
}

fn handle_cycle_due(info) {
    if is_due("handle_cycle_due") { start_cycle(); }
}

// The mean of the ODs of the single readings: MeasureOD, app.py:1649-1659.
fn mean_od(readings) {
    let sum = 0.0;
    for raw in readings {
        if raw.abs() > 0.001 && legacy_control.od_zero > 0.0 {
            let r = (legacy_control.od_zero / raw).ln() / 2.302585092994046;   // log10
            sum += r * hw.od.cal_b + r * r * hw.od.cal_a;
        }
    }
    sum / readings.len()
}

// The request for one fluorescence measurement: MeasureFP, app.py:1705-1724.
fn fp_request(k) {
    let fp = "fp" + k;
    let bands = [legacy_control[fp + "_base_band"], legacy_control[fp + "_emit1_band"]];
    let emit2 = legacy_control[fp + "_emit2_band"];
    if emit2 != "OFF" { bands.push(emit2); }
    #{ led: legacy_control[fp + "_led"], bands: bands, gain: legacy_control[fp + "_gain"],
       level: legacy_control[fp + "_level"] }
}

// Exports the result `m` of the measurement "fp1", ...
fn export_fp(fp, m) {
    if m == () { m = #{ base: 1.0, emit: [0.0, 0.0] }; }    // legacy's value of a failed reading
    legacy_control[fp + "_base"] = m.base;
    legacy_control[fp + "_emit1"] = m.emit[0];
    legacy_control[fp + "_emit2"] = if m.emit.len() > 1 { m.emit[1] } else { 0.0 };   // "OFF"
}

// The data row of a cycle (csvData, app.py:1809, and the records for plotting).
fn record_cycle(od_now, pumps) {
    let row = #{ od: od_now, cycles: legacy_control.cycles, pump1: pumps.p1, pump2: pumps.p2,
                 od_target: 0.0, growth_rate: 0.0, zigzag_target: persist.zigzag_target,
                 od_zero: legacy_control.od_zero, light: legacy_control.light_on };
    if legacy_control.od_on { row.od_target = legacy_control.od_target; }
    if legacy_control.zigzag_on { row.growth_rate = legacy_control.growth_rate; }
    for k in 1..4 {
        let on = legacy_control["fp" + k + "_on"];
        for s in ["base", "emit1", "emit2"] {
            let name = "fp" + k + "_" + s;
            row[name] = if on { legacy_control[name] } else { 0.0 };
        }
    }
    record(row);
}

// ---------------------------------------------------------------------------
// Regulation
// ---------------------------------------------------------------------------

// Pump targets for cycle `n`: RegulateOD, app.py:1949-2060. The result is not clamped.
fn regulate(n, od_now) {
    let target = legacy_control.od_target;
    if legacy_control.zigzag_on { target = zigzag(n, od_now); }
    if target <= 0.0 { target = 0.000001; }

    let p1 = 0.0;
    let times = persist.time_record;
    if n >= 3 && times.len() >= 2 {           // no pumping in the first cycles
        let od_past = persist.od_record[0];
        let minutes = (times[1] - times[0]) / 60.0;       // sic, see the header
        let growth = 0.0;
        if od_now > 0.0 && minutes != 0.0 { growth = (target / od_now).ln() / minutes; }
        let percent_per_min = 4.0 * 60.0 / legacy_control.volume;
        p1 = -1.0 * growth / percent_per_min;

        let err = od_now - target;
        let d = od_now - od_past;
        // Integrator 1: short-term, for an input pump with a poor seal. app.py:2008-2014.
        if err < 0.01 {
            persist.od_integral = 0.0;
        } else if d.abs() < 0.05 && err > 0.025 {
            persist.od_integral += 0.1 * err;
        }
        // Integrator 2, app.py:2016-2022.
        if err.abs() > 0.1 && d.abs() < 0.05 {
            persist.od_integral2 = 0.0;
        } else if d.abs() < 0.1 {
            persist.od_integral2 += 0.01 * err;
            p1 *= 0.7;                        // smaller gain near the set-point
        }
        p1 += persist.od_integral + persist.od_integral2;
        if d > 0.04 { p1 = 0.0; }             // a noisy jump
    }
    p1 = clamp(p1, 0.0, 0.02);
    if legacy_control.chemostat_on { p1 = legacy_control.chemostat_p1; }

    let dir2 = legacy_control.pump2_direction;
    let p2 = (p1 * 4.0 + 0.07) * dir2;
    p1 *= legacy_control.pump1_direction;
    if n % 5 == 1 { p2 = 0.25 * dir2; }       // a big output pump to keep the tubes clear

    // No medium added recently: pump 2 is not needed. Legacy sums record[-10..-2]
    // (not the newest entry), app.py:2036-2046.
    if n > 15 {
        let sum = p1.abs();
        let h = persist.pump1_record;
        for k in 0..(h.len() - 1) { sum += h[k].abs(); }
        if sum == 0.0 { p1 = 0.0; p2 = 0.0; }
    }
    #{ p1: p1, p2: p2 }
}

// The OD target in zigzag mode, and the growth-rate estimate: Zigzag, app.py:2064-2097.
fn zigzag(n, od_now) {
    let centre = legacy_control.od_target;
    let zig = legacy_control.zigzag_width;
    let last = od_now;
    if persist.od_record.len() > 0 { last = persist.od_record[0]; }

    if od_now < centre - zig && last < centre {
        if persist.zigzag_target != 5.0 { persist.zigzag_switch = n; }
        persist.zigzag_target = 5.0;          // grow: an excessively high OD
    } else if od_now > centre + zig && last > centre + zig {
        persist.zigzag_target = centre - zig * 1.5;       // dilute
        persist.zigzag_switch = n;
    }

    if n > 6 && n - persist.zigzag_switch > 5 && od_now > 0.0 && last > 0.0 && persist.zigzag_target == 5.0 {
        let g = (od_now.ln() - last.ln()) * 60.0;         // 1/h
        legacy_control.growth_rate = legacy_control.growth_rate * 0.95 + g * 0.05;
    }
    persist.zigzag_target
}
