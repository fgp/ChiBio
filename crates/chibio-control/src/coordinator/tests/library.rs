//! The script library and `validate_config` (docs/controlscripts.md, "describe, needs and the script
//! library"), and the variable metadata of the standard scripts.

use super::*;
use chibio_api::control::{ControlError, ScriptSource};
use chibio_api::vars::{Value, VarType};

fn lib_coordinator(rig: &Rig) -> Arc<Coordinator> {
    let mut cfg = rig.config();
    cfg.script_dir = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts"));
    let c = Coordinator::new(cfg, rig.clock.clone(), rig.hal.clone(), rig.trust.clone()).unwrap();
    c.join_current().unwrap();
    rig.settle();
    c
}

fn cfg(names: &[&str]) -> RunConfig {
    let path = |n: &str| {
        if n.starts_with('c') && n.len() == 2 { format!("std/custom/{n}.rhai") } else { format!("std/{n}.rhai") }
    };
    RunConfig {
        scripts: names
            .iter()
            .map(|n| ScriptSpec { name: n.to_string(), source: ScriptSource::Library { path: path(n) } })
            .collect(),
    }
}

fn messages(v: &[chibio_api::control::ConfigIssue]) -> Vec<String> {
    v.iter().map(|i| i.message.clone()).collect()
}

#[test]
fn the_library_lists_every_script_with_its_declarations() {
    let rig = Rig::new();
    let c = lib_coordinator(&rig);
    let lib = c.library().unwrap();
    let names: Vec<&str> = lib.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        ["thermostat", "od_calibration", "cycle", "c1", "c2", "c3", "c4", "c5", "c6", "legacy_control", "light"],
        "standard set first, then by path"
    );
    assert!(lib.iter().all(|s| s.error.is_none()), "{lib:#?}");
    let std: Vec<&str> = lib.iter().filter(|s| s.standard).map(|s| s.name.as_str()).collect();
    assert_eq!(std, ["thermostat", "od_calibration", "cycle"]);
    let get = |n: &str| lib.iter().find(|s| s.name == n).unwrap();
    assert_eq!(get("cycle").path, "std/cycle.rhai");
    assert_eq!(get("c1").path, "std/custom/c1.rhai");
    assert_eq!(get("cycle").needs, ["od_calibration"]);
    assert_eq!(get("light").needs, ["cycle"]);
    assert_eq!(get("thermostat").owns, ["heater"]);
    assert_eq!(get("cycle").owns, ["stir", "pump1", "pump2"]);
    assert!(get("cycle").title == "Cycle" && !get("cycle").description.is_empty());

    // Every declared variable carries the presentation the UI needs.
    for s in &lib {
        for m in s.options.iter().chain(&s.exports) {
            assert!(m.label.is_some() && m.group.is_some(), "{}: label/group missing", m.name);
        }
        assert!(s.options.iter().all(|m| m.writable && m.kind == chibio_api::vars::VarKind::Option));
        assert!(s.exports.iter().all(|m| m.kind == chibio_api::vars::VarKind::Exported));
    }
    let var = |s: &str, v: &str| {
        let n = format!("{s}.{v}");
        get(s).options.iter().chain(&get(s).exports).find(|m| m.name.as_str() == n).unwrap().clone()
    };
    let mode = var("cycle", "mode");
    assert_eq!(mode.ty, VarType::String);
    assert_eq!(mode.choices, ["turbidostat", "chemostat", "off"].map(Value::from));
    assert!(var("cycle", "fp2_led").choices.contains(&Value::from("LEDD")));
    assert!(var("cycle", "fp1_emit2_band").choices.contains(&Value::from("OFF")));
    assert!(!var("cycle", "fp1_base_band").choices.contains(&Value::from("OFF")));
    assert!(var("light", "led").choices.contains(&Value::from("LASER650")));
    assert!(var("cycle", "cycles").advanced);
    assert!(!var("cycle", "mode").advanced);
    assert_eq!(var("thermostat", "target").unit.as_deref(), Some("°C"));
    // Every string option of the standard scripts with a fixed vocabulary has choices.
    for s in &lib {
        for m in s.options.iter().filter(|m| m.ty == VarType::String) {
            assert!(!m.choices.is_empty(), "{} has no choices", m.name);
        }
    }
    let cal = get("od_calibration");
    assert!(cal.exports.iter().any(|m| m.name.as_str() == "od_calibration.calibrated_at"));
}

#[test]
fn a_broken_library_file_is_listed_with_its_error() {
    let rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/ok.rhai"), "own([\"stir\"]);\n").unwrap();
    std::fs::write(dir.path().join("bad.rhai"), "let x = ;").unwrap();
    std::fs::write(dir.path().join("Bad Name.rhai"), "").unwrap();
    std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
    let mut conf = rig.config();
    conf.script_dir = dir.path().to_path_buf();
    let c = Coordinator::new(conf, rig.clock.clone(), rig.hal.clone(), rig.trust.clone()).unwrap();
    let lib = c.library().unwrap();
    let by: Vec<(&str, &str, bool)> =
        lib.iter().map(|s| (s.name.as_str(), s.path.as_str(), s.error.is_some())).collect();
    assert_eq!(by, [("Bad Name", "Bad Name.rhai", true), ("bad", "bad.rhai", true), ("ok", "sub/ok.rhai", false)]);
    assert_eq!(lib[2].owns, ["stir"]);
    assert_eq!(lib[2].title, "ok");
}

#[test]
fn validate_config_reports_errors_and_warnings() {
    let rig = Rig::new();
    let c = lib_coordinator(&rig);
    // The standard set is fine and quiet (the OD calibration and the cycle share the stirrer by design).
    let ok = c.validate_config(cfg(&["thermostat", "od_calibration", "cycle"])).unwrap();
    assert!(ok.errors.is_empty() && ok.warnings.is_empty(), "{ok:?}");

    // Missing requirements.
    let r = c.validate_config(cfg(&["cycle"])).unwrap();
    assert_eq!(r.errors.len(), 1, "{r:?}");
    assert_eq!(r.errors[0].script.as_deref(), Some("cycle"));
    assert!(r.errors[0].message.contains("needs the script `od_calibration`"), "{r:?}");
    let r = c.validate_config(cfg(&["od_calibration", "c2"])).unwrap();
    assert!(messages(&r.errors)[0].contains("`cycle`"), "{r:?}");

    // Resource conflicts are warnings.
    let r = c.validate_config(cfg(&["od_calibration", "cycle", "light", "c1"])).unwrap();
    assert!(r.errors.is_empty());
    assert_eq!(
        messages(&r.warnings),
        ["light and c1 both control led_d, led_f: only one of them can be switched on at a time"]
    );
    let r = c.validate_config(cfg(&["od_calibration", "cycle", "c2", "c3", "c4"])).unwrap();
    assert!(r.errors.is_empty());
    assert_eq!(
        messages(&r.warnings),
        ["c2, c3 and c4 all control uv: only one of them can be switched on at a time"]
    );

    // Everything at once: every problem is reported, not just the first.
    let bad = RunConfig {
        scripts: vec![
            ScriptSpec { name: "cycle".into(), source: ScriptSource::Library { path: "std/cycle.rhai".into() } },
            ScriptSpec { name: "gone".into(), source: ScriptSource::Library { path: "std/nope.rhai".into() } },
            ScriptSpec { name: "syn".into(), source: ScriptSource::Inline { code: "let x = ;".into() } },
            ScriptSpec { name: "cycle".into(), source: ScriptSource::Library { path: "std/cycle.rhai".into() } },
            ScriptSpec { name: "up".into(), source: ScriptSource::Library { path: "../x.rhai".into() } },
        ],
    };
    let r = c.validate_config(bad).unwrap();
    let scripts: Vec<_> = r.errors.iter().map(|e| e.script.clone().unwrap_or_default()).collect();
    assert_eq!(scripts, ["gone", "syn", "cycle", "up", "cycle"], "{r:?}");
    let empty = c.validate_config(RunConfig { scripts: vec![] }).unwrap();
    assert_eq!(messages(&empty.errors), ["no scripts selected: choose at least one"]);
}

#[test]
fn join_runs_the_same_checks() {
    let rig = Rig::new();
    let c = lib_coordinator(&rig);
    // Errors refuse the join (and nothing is left behind) ...
    match c.join(cfg(&["thermostat", "cycle"])) {
        Err(ControlError::InvalidArgument { message }) => {
            assert!(message.contains("needs the script `od_calibration`"), "{message}")
        }
        r => panic!("{r:?}"),
    }
    assert!(!c.status().unwrap().joined);
    match c.join(RunConfig { scripts: vec![] }) {
        Err(ControlError::InvalidArgument { .. }) => {}
        r => panic!("{r:?}"),
    }
    // ... a script that does not load is still a `Script` error ...
    match c.join(inline(&[("syn", "let x = ;")])) {
        Err(ControlError::Script { script, .. }) => assert_eq!(script, "syn"),
        r => panic!("{r:?}"),
    }
    // ... warnings do not stop it.
    assert!(!c.validate_config(cfg(&["od_calibration", "cycle", "light", "c1"])).unwrap().warnings.is_empty());
    c.join(cfg(&["od_calibration", "cycle", "light", "c1"])).unwrap();
    assert!(c.status().unwrap().joined);
    // The dry run works once joined, too, and changes nothing.
    assert!(c.validate_config(cfg(&["cycle"])).unwrap().errors.len() == 1);
    assert_eq!(c.status().unwrap().scripts.len(), 4);
}
