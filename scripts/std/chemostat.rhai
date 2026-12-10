// std/chemostat.rhai: moves the liquid: stirs it, and once a minute pumps.
//
// Every minute the stirrer stops. Once the culture has settled, other scripts
// may measure (they hold `chemostat.settled`). Then waste is pumped out, the
// stirrer starts again, and medium is pumped in.
//
// The pump rates may be set by the user or by another script.

describe(#{ title: "Chemostat", standard: true,
            description: "Stirs, and exchanges medium at the given pump rates." });
own(["stir", "pump1", "pump2"]);
export("stir_level", #{ direction: "input", default: 0.5, min: 0.0, max: 1.0, label: "Stirring level", group: "Stirring", step: 0.1, precision: 2 });
export("pump1_rate", #{ default: 0.0, min: 0.0, max: 1.0, direction: "bidirectional", record: true,
                        label: "Medium pump rate", group: "Pumps", plot: "Pumps", precision: 4, description: "share of the time that pump 1 runs" });
export("pump2_rate", #{ default: 0.0, min: 0.0, max: 1.0, direction: "bidirectional", record: true,
                        label: "Waste pump rate", group: "Pumps", plot: "Pumps", precision: 4, description: "share of the time that pump 2 runs" });
condition("settled");                    // still: measure now

const PERIOD = 60.0;

state.step = "";                         // of this minute: "settling", "measuring", "pumping"

on(every(PERIOD), "handle_tick");
on(released("settled"), "handle_measured");
on(event("chemostat.pumped_out"), "handle_pumped_out");

// Steps that are late, when the next minute has begun already (after a pause),
// are skipped: nothing may be measured while the stirrer is on.
fn handle_tick(info) {
    state.step = "settling";
    hw.stir.level = 0.0;
    on(after(5.0), "handle_settled");
}
fn handle_settled(info) {
    state.step = "measuring";
    emit("settled");
}

fn handle_measured(info) {
    if state.step != "measuring" { return; }
    state.step = "pumping";
    let secs = chemostat.pump2_rate * PERIOD;
    if secs > 0.0 { pump_run("pump2", secs, #{ done: "pumped_out" }); } else { refill(); }
}
fn handle_pumped_out(info) {
    if state.step == "pumping" { refill(); }
}

fn refill() {
    hw.stir.level = chemostat.stir_level;
    let secs = chemostat.pump1_rate * PERIOD;
    if secs > 0.0 { pump_run("pump1", secs); }
}
