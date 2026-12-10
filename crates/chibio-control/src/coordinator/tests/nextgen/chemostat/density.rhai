// density.rhai: measures the OD.

describe(#{ title: "Density", description: "Measures the OD whenever the culture has settled." });
needs(["chemostat"]);
option("zero", #{ default: 20000.0, min: 1.0, label: "Zero (raw reading of the blank)" });
export("value", #{ default: 0.0, unit: "OD", record: true, label: "OD", precision: 3 });
on(event("chemostat.settled"), "handle_settled");

// The legacy OD formula, per reading.
fn od_of(readings) {
    let sum = 0.0;
    for raw in readings {
        let r = (density.zero / raw).ln() / 2.302585092994046;
        sum += hw.od.cal_b * r + hw.od.cal_a * r * r;
    }
    sum / readings.len()
}

fn handle_settled(info) {
    hold("chemostat.settled", 10.0);
    measure(#{ od: 4 }, "handle_od");
}

fn handle_od(info, result) {
    release("chemostat.settled");
    density.value = od_of(result.od);
    emit("measured", density.value);
}
