//! Pins the Rhai behaviours the runtime relies on (rhai is pinned to 1.27;
//! REFACTORING.md §5.4.10). If one of these fails after a Rhai upgrade, the
//! device-variable / `state` design needs revisiting.

use super::*;

#[test]
fn shared_resolver_values_are_writable() {
    // The resolver returns a *shared* handle; a write through the indexer
    // must reach the store (a plain value would be "constant").
    let h = harness();
    h.run(&[("w", r#"own(["stir"]); on(every(5.0), "run"); fn run(ev) { stir.level = 0.5; stir.level += 0.25; }"#)]);
    assert_eq!(h.f("stir.level"), 0.75);
    assert!(h.errors("w").is_empty());
}

#[test]
fn resolver_works_inside_helper_functions() {
    let h = harness();
    h.run(&[(
        "w",
        r#"own(["stir"]); on(every(5.0), "run"); state.v = 0.0;
           fn inner() { stir.level = 0.25; state.v = temp.ir + stir.level; }
           fn outer() { inner(); }
           fn run(ev) { outer(); }"#,
    )]);
    assert_eq!(h.state("w")["v"], 26.25);
}

#[test]
fn state_mutations_write_back_through_the_indexer() {
    let h = harness();
    h.run(&[(
        "w",
        r#"on(every(5.0), "run"); state.c = 0; state.l = []; state.m = #{ x: 1, y: [1] };
           fn bump() { state.c += 1; state.m.y.push(2); }
           fn run(ev) { state.c += 1; state.l.push("a"); state.m.x = 3; bump(); }"#,
    )]);
    assert_eq!(
        serde_json::Value::Object(h.state("w")),
        serde_json::json!({"c": 2, "l": ["a"], "m": {"x": 3, "y": [1, 2]}})
    );
}

#[test]
fn locals_shadow_namespaces() {
    let h = harness();
    h.run(&[(
        "w",
        r#"on(every(5.0), "run"); state.v = 0.0;
           fn f(stir) { stir.level }
           fn run(ev) { let heater = #{ duty: 7.0 }; state.v = heater.duty + f(#{ level: 1.0 }); }"#,
    )]);
    assert_eq!(h.state("w")["v"], 8.0);
}

#[test]
fn constants_global_and_direct() {
    let h = harness();
    h.run(&[(
        "w",
        r#"const K = 2; const L = [1, 2];
           on(every(5.0), "run"); state.v = 0;
           fn helper() { K + global::K + L.len() }
           fn run(ev) { state.v = K + global::K + helper(); }"#,
    )]);
    assert_eq!(h.state("w")["v"], 10);
}

#[test]
fn no_file_access_or_eval() {
    let h = harness();
    assert!(h.load(&[("w", r#"import "x" as y;"#)]).is_err());
    assert!(h.load(&[("w", r#"eval("1");"#)]).is_err());
    assert!(h.load(&[("w", r#"fn f(ev) { timestamp() }"#)]).is_ok());
    h.run(&[("w", r#"on(every(5.0), "run"); fn run(ev) { timestamp(); }"#)]);
    assert!(h.errors("w")[0].contains("timestamp"), "{:?}", h.errors("w"));
}

/// The worked examples of docs/SCRIPTING.md §9 load and run.
#[test]
fn scripting_md_examples_load_and_run() {
    let doc = include_str!("../../../../../docs/SCRIPTING.md");
    let ex = &doc[doc.find("## 9. Worked examples").unwrap()..];
    let blocks: Vec<&str> = ex
        .split("```rhai\n")
        .skip(1)
        .map(|b| &b[..b.find("```").unwrap()])
        .collect();
    assert_eq!(blocks.len(), 2);
    let h = harness();
    h.reactor.set_spectrum_fn(|r| vec![30000; r.bands.len()]);
    h.load(&[("thermostat", blocks[0]), ("cycle", blocks[1])]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    super::activate_all(&h.host);
    h.adv(150.0);
    assert!(h.errors("thermostat").is_empty(), "{:?}", h.errors("thermostat"));
    assert!(h.errors("cycle").is_empty(), "{:?}", h.errors("cycle"));
    assert_eq!(h.state("cycle")["cycles"], 3);
    assert!(h.f("cycle.od") > 0.0);
    assert!(h.f("heater.duty") > 0.0);
}
