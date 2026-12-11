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
const FLUSH = 0.25;                      // as in legacy

state.minute = 0;
state.idle = 1000;                       // minutes since medium was last pumped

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

// Both pumps start together, and the stirrer once the waste pump is done. As in legacy,
// the waste pump also runs in the 10 minutes after the last medium, and every fifth
// minute for longer, to keep its tubes clear.
fn handle_measured(info) {
    let medium = chemostat.pump1_rate;
    let least = 4.0 * medium + 0.07;                        // as in legacy
    if medium > 0.0 && chemostat.pump2_rate < least - 0.001 {
        log_warn(`the waste pump rate ${chemostat.pump2_rate} is too low for the medium pump rate ${medium}: raised to ${least}`);
        chemostat.pump2_rate = least;
    }

    state.minute += 1;
    state.idle = if medium > 0.0 { 0 } else { state.idle + 1 };
    let waste = chemostat.pump2_rate;
    if state.idle <= 10 {
        waste = max(waste, if state.minute % 5 == 1 { FLUSH } else { least });
    }

    if waste > 0.0 { pump_run("pump2", waste * PERIOD, #{ done: "pumped_out" }); } else { stir(); }
    if medium > 0.0 { pump_run("pump1", medium * PERIOD); }
}
fn handle_pumped_out(info) { stir(); }

fn stir() { hw.stir.level = chemostat.stir_level; }
