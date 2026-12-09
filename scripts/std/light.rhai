// std/light.rhai -- light actuation (legacy `LightActuation` / `SetLightActuation`).
//
// The chosen LED is on from the end of the measurement (after OD / FP and the
// regulation step) until the end of the cycle, and off during the next
// cycle's settling and measurement.
//
// Requires `std/cycle.rhai` in the same run: the cycle sets
// `cycle.light_until` (the end of its 60 s period) after each measurement;
// this script switches the LED on while `now() < cycle.light_until` and off
// otherwise. It follows every 2 s, so on / off edges lag the cycle by up to
// 2 s (measurements are atomic HAL operations and never see this script's
// light). If the cycle script stops or fails, the LED goes off at the end of
// the last period.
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
// script (legacy used the LED's own target, set from the LED panel); the
// 2 s lag described above; no separate "Light.record" list (`light.active`
// is recorded instead).

own(["led_a", "led_b", "led_c", "led_d", "led_e", "led_f", "led_g", "laser"]);

option("enabled", #{ default: true });
option("led", #{ default: "LEDD", description: "LEDA..LEDG or LASER650" });
option("level", #{ min: 0.0, max: 1.0, default: 0.1 });
export("active", #{ default: false, record: true });

const FOLLOW_S = 2.0;
on(every(FOLLOW_S), "handle_tick");

state.current = "";     // the namespace currently on ("" = none)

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
        "led_a" => { led_a.level = v },
        "led_b" => { led_b.level = v },
        "led_c" => { led_c.level = v },
        "led_d" => { led_d.level = v },
        "led_e" => { led_e.level = v },
        "led_f" => { led_f.level = v },
        "led_g" => { led_g.level = v },
        "laser" => { laser.level = v },
        _ => ()
    }
}

fn handle_tick(ev) {
    let want = "";
    if light.enabled && now() < cycle.light_until {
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
