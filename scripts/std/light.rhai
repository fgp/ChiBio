// std/light.rhai -- light actuation (legacy `LightActuation` / `SetLightActuation`).
//
// The chosen LED is on from the end of the measurement (after OD / FP and the
// regulation step) until the end of the cycle, and off during the next
// cycle's settling and measurement.
//
// Requires `std/cycle.rhai` in the same run. The LED goes on at the event
// `cycle.measured` and off at `cycle.started` (the next cycle's settling).
// If no new cycle starts within MAX_ON_S (the cycle script stopped or
// failed), the LED goes off then. A 2 s tick applies option changes
// (enabled / led / level) and that time limit.
//
// Owns: led_a ... led_g and laser. (Not led_h / led_i / led_v, which the
// virtual white LED would tie together; and not shared with `custom/c1`,
// which owns led_d and led_f: do not attach both.)
// Options:  enabled (bool, default true; legacy Light.ON)
//           led     "LEDA".."LEDG" or "LASER650" (default "LEDD")
//           level   0..1, default 0.1 (legacy LED default intensity; for the
//                   laser, 0.5 is the legacy default)
// Exports:  active (bool, record): the LED is currently on.
//
// Intended deviations from legacy: the LED level is an option of this
// script (legacy used the LED's own target, set from the LED panel); no
// separate "Light.record" list (`light.active`
// is recorded instead).

describe(#{ title: "Light",
            description: "One chosen LED (or the laser) is on between the end of a measurement and the next cycle." });
needs(["cycle"]);
own(["led_a", "led_b", "led_c", "led_d", "led_e", "led_f", "led_g", "laser"]);

option("enabled", #{ default: true, label: "Light on", group: "Light" });
option("led", #{ default: "LEDD", label: "LED", group: "Light",
                 choices: ["LEDA", "LEDB", "LEDC", "LEDD", "LEDE", "LEDF", "LEDG", "LASER650"],
                 description: "LEDA..LEDG or LASER650" });
option("level", #{ min: 0.0, max: 1.0, default: 0.1, label: "Intensity", group: "Light", step: 0.05, precision: 2 });
export("active", #{ default: false, record: true, label: "Light is on", group: "Status" });

const FOLLOW_S = 2.0;
const MAX_ON_S = 60.0;  // one cycle period
on(every(FOLLOW_S), "handle_tick");
on(event("cycle.measured"), "handle_measured");
on(event("cycle.started"), "handle_started");

state.current = "";     // the namespace currently on ("" = none)
state.off_at = 0.0;     // experiment time at which the LED goes off

fn ns_of(led) {
    switch led {
        "LEDA" => "led_a",
        "LEDB" => "led_b",
        "LEDC" => "led_c",
        "LEDD" => "led_d",
        "LEDE" => "led_e",
        "LEDF" => "led_f",
        "LEDG" => "led_g",
        "LASER650" => "laser",
        _ => ""
    }
}

fn set_level(ns, v) {
    switch ns {
        "led_a" => { hw.led_a.level = v },
        "led_b" => { hw.led_b.level = v },
        "led_c" => { hw.led_c.level = v },
        "led_d" => { hw.led_d.level = v },
        "led_e" => { hw.led_e.level = v },
        "led_f" => { hw.led_f.level = v },
        "led_g" => { hw.led_g.level = v },
        "laser" => { hw.laser.level = v },
        _ => ()
    }
}

fn handle_measured(info) {
    state.off_at = info.time + MAX_ON_S;
    apply();
}

fn handle_started(info) {
    state.off_at = 0.0;
    apply();
}

fn handle_tick(info) { apply(); }

fn apply() {
    let want = "";
    if light.enabled && now() < state.off_at {
        want = ns_of(light.led);
        if want == "" {
            log_warn("light.led must be LEDA..LEDG or LASER650");
        }
    }
    if state.current != "" && state.current != want {
        set_level(state.current, 0.0);       // the LED was changed or switched off
        state.current = "";
    }
    if want != "" {
        set_level(want, light.level);
        state.current = want;
    }
    light.active = want != "";
}
