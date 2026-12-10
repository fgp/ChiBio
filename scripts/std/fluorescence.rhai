// std/fluorescence.rhai: measures the fluorescence.

describe(#{ title: "Fluorescence", description: "Measures the fluorescence whenever the culture has settled." });
needs(["chemostat"]);
export("base",     #{ default: 0.0, record: true, label: "Base", group: "Fluorescence" });
export("emission", #{ default: 0.0, record: true, label: "Emission", group: "Fluorescence" });
on(event("chemostat.settled"), "handle_settled");

fn handle_settled(info) {
    hold("chemostat.settled", 10.0);
    measure(#{ fp: #{ gfp: #{ led: "LEDB", bands: ["CLEAR", "nm510"], gain: 10 } } }, "handle_fp");
}

fn handle_fp(info, result) {
    release("chemostat.settled");
    if result.fp.gfp == () { log_error(`fluorescence measurement failed: ${info.error}`); return; }
    fluorescence.base     = result.fp.gfp.base;
    fluorescence.emission = result.fp.gfp.emit[0];
}
