// turbidostat.rhai: sets the chemostat's pump rates from the OD.

describe(#{ title: "Turbidostat", description: "Keeps the OD at the target by setting the chemostat's pump rates." });
needs(["chemostat", "density"]);
option("target", #{ default: 0.5, min: 0.01, max: 10.0, unit: "OD", label: "OD target", step: 0.05, precision: 3 });
option("volume", #{ default: 20.0, min: 1.0, max: 50.0, unit: "ml", label: "Culture volume" });
option("flow",   #{ default: 4.0, min: 0.01, max: 10.0, unit: "ml/s", label: "Flow of pump 1" });   // 4: as in legacy

const MAX_RATE = 0.02;                   // as in legacy

on(event("chemostat.settled"), "handle_settled");
on(updated("density.value"),   "handle_density");

fn handle_settled(info) { hold("chemostat.settled", 10.0); }   // pump only once the rates are set

fn handle_density(info, value) {
    release("chemostat.settled");
    let rate1 = 0.0;
    let rate2 = 0.0;
    if value > turbidostat.target {
        // Dilutes to the target within a minute.
        let ml = turbidostat.volume * (value / turbidostat.target).ln();
        rate1 = min(ml / turbidostat.flow / 60.0, MAX_RATE);
        rate2 = 4.0 * rate1 + 0.07;      // as in legacy
    }
    chemostat.pump1_rate = rate1;
    chemostat.pump2_rate = rate2;
}
