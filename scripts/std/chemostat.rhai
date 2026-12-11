// std/chemostat.rhai: moves the liquid: stirs it, and once a minute pumps.
//
// Every minute the stirrer stops. Once the culture has settled, other scripts
// may measure (they hold `chemostat.settled`). Then waste is pumped out, the
// stirrer starts again, and medium is pumped in.
//
// The pump rates may be set by the user or by another script. If the waste pump
// would not keep up with the medium pump, its rate is raised.

describe(#{ title: "Chemostat", standard: true,
            description: "Stirs, and exchanges medium at the given pump rates." });
own(["stir", "pump1", "pump2"]);
export("stir_level", #{ direction: "input", default: 0.5, min: 0.0, max: 1.0, label: "Stirring level", group: "Stirring", step: 0.1, precision: 2 });
export("pump1_rate", #{ default: 0.0, min: 0.0, max: 0.15, direction: "bidirectional", record: true,
                        label: "Medium pump rate", group: "Pumps", plot: "Pumps", precision: 4, description: "share of the time that pump 1 runs" });
export("pump2_rate", #{ default: 0.0, min: 0.0, max: 1.0, direction: "bidirectional", record: true,
                        label: "Waste pump rate", group: "Pumps", plot: "Pumps", precision: 4, description: "share of the time that pump 2 runs" });
condition("settled");                    // still: measure now

const PERIOD = 60.0;

// What is left of the previous minute (after a pause) is dropped.
on(every(PERIOD), "handle_tick", #{ clear_events: true });
on(released("settled"), "handle_measured");
on(event("chemostat.pumped_out"), "handle_pumped_out");

fn handle_tick(info) {
    if is_held("settled") { return; }    // somebody is still measuring: skip this minute
    hw.stir.level = 0.0;
    on(after(5.0), "handle_settled");
}
fn handle_settled(info) { emit("settled"); }

fn handle_measured(info) {
    let least = if chemostat.pump1_rate > 0.0 { 4.0 * chemostat.pump1_rate + 0.07 } else { 0.0 };   // as in legacy
    if chemostat.pump2_rate < least - 0.001 {
        log_warn(`the waste pump rate ${chemostat.pump2_rate} is too low for the medium pump rate ${chemostat.pump1_rate}: raised to ${least}`);
        chemostat.pump2_rate = least;
    }
    let secs = chemostat.pump2_rate * PERIOD;
    if secs > 0.0 { pump_run("pump2", secs, #{ done: "pumped_out" }); } else { refill(); }
}
fn handle_pumped_out(info) { refill(); }

fn refill() {
    hw.stir.level = chemostat.stir_level;
    let secs = chemostat.pump1_rate * PERIOD;
    if secs > 0.0 { pump_run("pump1", secs); }
}
