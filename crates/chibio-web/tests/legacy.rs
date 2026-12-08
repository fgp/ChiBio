//! The legacy UI adapter: routes, `/getSysdata/` shape, and a standard
//! experiment driven through the legacy routes.

mod common;

use axum::http::StatusCode;
use chibio_api::vars::Value;
use common::*;
use serde_json::{Value as Json, json};

/// Every `data.<path>` that `static/HTMLScripts.js` reads. Paths ending in
/// `.toFixed` must be numbers, `.toString` arrays; the rest must exist.
fn js_paths() -> Vec<String> {
    let js = std::fs::read_to_string(repo_root().join("static/HTMLScripts.js")).unwrap();
    let mut out = vec![];
    let mut rest = js.as_str();
    while let Some(i) = rest.find("data.") {
        // must be a word boundary before `data.`
        let prev = rest[..i].chars().last();
        let tail = &rest[i + 5..];
        let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.')).unwrap_or(tail.len());
        if !prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            let p = tail[..end].to_string();
            if !p.starts_with("add") && !out.contains(&p) {
                out.push(p);
            }
        }
        rest = &rest[i + 5 + end..];
    }
    assert!(out.len() > 100, "found only {} paths", out.len());
    out
}

fn lookup<'a>(v: &'a Json, path: &str) -> Option<&'a Json> {
    let mut cur = v;
    for part in path.split('.') {
        cur = cur.get(part)?;
    }
    Some(cur)
}

fn check_shape(d: &Json) {
    for p in js_paths() {
        if let Some(base) = p.strip_suffix(".toFixed") {
            let v = lookup(d, base).unwrap_or_else(|| panic!("missing {base}"));
            assert!(v.is_number(), "{base} = {v}");
        } else if let Some(base) = p.strip_suffix(".toString") {
            let v = lookup(d, base).unwrap_or_else(|| panic!("missing {base}"));
            assert!(v.is_array(), "{base} = {v}");
        } else {
            let base = p.strip_suffix(".length").unwrap_or(&p);
            assert!(lookup(d, base).is_some(), "missing {base}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn serves_index_and_static() {
    let s = Stack::new();
    let (st, h, body) = s.raw_h("GET", "/", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(h["content-type"].to_str().unwrap().starts_with("text/html"));
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains("Chi.Bio"));
    assert!(!html.contains("{{"), "template expression left in the page");
    assert!(html.contains("/static/HTMLScripts.js"));
    assert!(html.contains("/static/chibio-ui.js"));
    for f in ["HTMLScripts.js", "chibio-ui.js"] {
        let (st, body) = s.raw("GET", &format!("/static/{f}"), None).await;
        assert_eq!(st, StatusCode::OK, "{f}");
        assert!(!body.is_empty());
    }
    let (st, _) = s.raw("GET", "/static/nope.js", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn sysdata_shape_and_values() {
    let s = Stack::new();
    let (st, d) = s.get("/getSysdata/").await;
    assert_eq!(st, StatusCode::OK);
    check_shape(&d);
    assert_eq!(d["UIDevice"], "M0");
    assert_eq!(d["DeviceID"], A);
    assert_eq!(d["presentDevices"], json!({"M0":1,"M1":0,"M2":1,"M3":0,"M4":0,"M5":0,"M6":0,"M7":0}));
    assert_eq!(d["Version"]["LED"], 2);
    assert_eq!(d["ThermometerIR"]["current"], 36.25);
    assert_eq!(d["ThermometerInternal"]["current"], 30.5);
    assert_eq!(d["ThermometerExternal"]["current"], 21.0);
    assert_eq!(d["Thermostat"]["target"], 37.0);
    assert_eq!(d["Thermostat"]["ON"], 1);
    assert_eq!(d["OD"]["current"], 0.512);
    assert_eq!(d["OD"]["target"], 0.5);
    assert_eq!(d["OD"]["ON"], 1);
    assert_eq!(d["OD0"]["target"], 65000.0);
    assert_eq!(d["OD0"]["raw"], 42000.0);
    assert_eq!(d["Volume"]["target"], 20.0);
    assert_eq!(d["Experiment"]["ON"], 0);
    assert_eq!(d["Experiment"]["startTime"], " Waiting ");
    assert_eq!(d["LEDA"]["ON"], 0);
    assert_eq!(d["LEDA"]["target"], 0.1); // legacy default
    assert_eq!(d["Stir"]["target"], 0.5);
    // History: seconds on the x axis, columns from the recorded variables.
    assert_eq!(d["time"]["record"], json!([0.0, 60.0, 120.0]));
    assert_eq!(d["OD"]["record"], json!([0.1, 0.2, 0.30000000000000004]));
    assert_eq!(d["ThermometerIR"]["record"].as_array().unwrap().len(), 3);
    assert_eq!(d["Pump1"]["record"], json!([0.0, 0.0, 0.0])); // not recorded: zeros
    // The extension for the UI additions.
    assert_eq!(d["Chibio"]["clock"]["trusted"], true);
    assert_eq!(d["Chibio"]["experiment"], Json::Null);
    assert_eq!(d["Chibio"]["banners"], json!([]));
    assert_eq!(d["Chibio"]["reactor"]["device_id"], A);
    // The history query asked for exactly the mapped variables.
    let q = s.a.st.lock().unwrap().last_history.clone().unwrap();
    let names = q.names.unwrap();
    assert!(names.contains(&"cycle.od".to_string()) && names.contains(&"pump1.rate".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn sysdata_without_reactors_still_has_the_shape() {
    let s = Stack::new();
    s.sup.st.lock().unwrap().entries.clear();
    let (st, d) = s.get("/getSysdata/").await;
    assert_eq!(st, StatusCode::OK);
    check_shape(&d);
    assert_eq!(d["presentDevices"]["M0"], 0);
    assert_eq!(d["DeviceID"], "");
    // and actions fail cleanly
    let (st, e) = s.post("/SetOutputOn/LEDA/2/0", None).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::NOT_FOUND, "not_found"));
}

#[tokio::test(flavor = "multi_thread")]
async fn banners_for_faults_and_script_errors() {
    use chibio_api::control::*;
    use chibio_api::hal::{FaultReason, ReactorState};
    use chibio_api::safety::{HeaterLock, HeaterLockReason};
    let s = Stack::new();
    {
        let mut st = s.a.st.lock().unwrap();
        st.heater_lock = Some(HeaterLock {
            reason: HeaterLockReason::OverTemperature { ir_c: 36.4, cutoff_c: 36.0 },
            since: chibio_api::EpochMs(1),
            trips_in_window: 1,
            latched: true,
        });
        st.scripts[1].state = ScriptState::Failed { error: "too many operations".into() };
        st.scripts[0].consecutive_failures = 2;
        st.scripts[0].last_error = Some(ScriptErrorInfo {
            message: "IR thermometer did not answer".into(),
            handler: Some("control".into()),
            line: Some(12),
            column: Some(5),
            at: chibio_api::EpochMs(1),
        });
        st.run_state = RunState::Paused { reason: "device faulted".into() };
        st.alerts = vec!["old <b>alert</b>".into()];
    }
    s.sup.st.lock().unwrap().entries[0].hal_state =
        ReactorState::Faulted { reason: FaultReason::InitFailed { detail: "no ack".into() } };
    let (_, d) = s.get("/getSysdata/").await;
    let text: Vec<String> =
        d["Chibio"]["banners"].as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap().to_string()).collect();
    let all = text.join("\n");
    assert!(all.contains("faulted"), "{all}");
    assert!(all.contains("Heater locked"), "{all}");
    assert!(all.contains("Script cycle failed") && all.contains("too many operations"), "{all}");
    assert!(all.contains("line 12, column 5"), "{all}");
    assert!(all.contains("paused"), "{all}");
    assert_eq!(d["Experiment"]["ON"], 1); // paused counts as running
    assert!(d["Terminal"]["text"].as_str().unwrap().contains("old &lt;b&gt;alert&lt;/b&gt;"));
    s.sup.st.lock().unwrap().hal_up = false;
    let (_, d) = s.get("/getSysdata/").await;
    assert!(d["Chibio"]["banners"][0]["text"].as_str().unwrap().contains("HAL"));
}

#[tokio::test(flavor = "multi_thread")]
async fn clock_banner_data() {
    let s = Stack::with_time(unconfirmed());
    let (_, d) = s.get("/getSysdata/").await;
    let c = &d["Chibio"]["clock"];
    assert_eq!(c["trusted"], false);
    assert_eq!(c["unconfirmed"], true);
    assert_eq!(c["trust"], "unconfirmed");
    assert_eq!(c["unconfirmed_since"], 946_684_000_000_i64);
}

#[tokio::test(flavor = "multi_thread")]
async fn change_device_and_slot_addressing() {
    let s = Stack::new();
    let (st, _) = s.post("/changeDevice/M2", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!((d["UIDevice"].as_str().unwrap(), d["DeviceID"].as_str().unwrap()), ("M2", B));
    // Empty slot: ignored.
    s.post("/changeDevice/M5", None).await;
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["UIDevice"], "M2");
    let (st, _) = s.post("/changeDevice/X9", None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // "0" = the UI device (M2 = B); "M0" addresses A explicitly.
    s.post("/SetOutputTarget/LEDA/0/0.2", None).await;
    s.post("/SetOutputOn/LEDA/1/0", None).await;
    assert_eq!(s.b.value("led_a.level"), Value::Float(0.2));
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.0));
    s.post("/SetOutputOn/LEDA/1/M0", None).await;
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.1));

    // If the selected device disappears, the UI falls back to the first present slot.
    s.sup.st.lock().unwrap().entries.retain(|e| e.slot != Some(chibio_api::Slot::M2));
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["UIDevice"], "M0");
}

#[tokio::test(flavor = "multi_thread")]
async fn output_target_on_off_and_clamping() {
    let s = Stack::new();
    // Setting a target while off remembers it only.
    assert_eq!(s.post("/SetOutputTarget/LEDA/0/0.3", None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.0));
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!((d["LEDA"]["target"].clone(), d["LEDA"]["ON"].clone()), (json!(0.3), json!(0)));

    // Flip on: the remembered target reaches the variable.
    assert_eq!(s.post("/SetOutputOn/LEDA/2/0", None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.3));
    assert_eq!(s.a.owner("led_a.level").to_string(), "manual");
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!((d["LEDA"]["target"].clone(), d["LEDA"]["ON"].clone()), (json!(0.3), json!(1)));

    // Changing the target while on applies at once; values are clamped like the legacy code.
    s.post("/SetOutputTarget/LEDA/0/7", None).await;
    assert_eq!(s.a.value("led_a.level"), Value::Float(1.0));
    s.post("/SetOutputTarget/LEDA/0/-2", None).await;
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.0)); // clamped to 0: off again
    s.post("/SetOutputTarget/LEDA/0/0.25", None).await;
    s.post("/SetOutputOn/LEDA/1/0", None).await; // force on
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.25));
    s.post("/SetOutputOn/LEDA/1/0", None).await; // force on again: still on
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.25));
    s.post("/SetOutputOn/LEDA/2/0", None).await; // flip off
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.0));
    s.post("/SetOutputOn/LEDA/0/0", None).await; // force off when off: stays off
    assert_eq!(s.a.value("led_a.level"), Value::Float(0.0));

    // Other raw items: UV, laser, white LED, pump 3 (free), including direction.
    for (item, var) in [("UV", "uv.level"), ("LASER650", "laser.level"), ("LEDV", "led_v.level"), ("LEDH", "led_h.level")] {
        assert_eq!(s.post(&format!("/SetOutputOn/{item}/1/0"), None).await.0, StatusCode::NO_CONTENT, "{item}");
        assert_ne!(s.a.value(var), Value::Float(0.0), "{item}");
    }
    s.post("/SetOutputTarget/Pump3/0/0.4", None).await;
    s.post("/SetOutputOn/Pump3/2/0", None).await;
    assert_eq!(s.a.value("pump3.rate"), Value::Float(0.4));
    s.post("/Direction/Pump3/0", None).await;
    assert_eq!(s.a.value("pump3.rate"), Value::Float(-0.4));
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["Pump3"]["target"], -0.4);
    assert_eq!(d["Pump3"]["ON"], 1);
    assert_eq!(d["Pump3"]["direction"], -1.0);

    // Bad requests.
    assert_eq!(s.post("/SetOutputTarget/LEDA/0/abc", None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(s.post("/SetOutputTarget/LEDA/0/NaN", None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(s.post("/SetOutputTarget/Bogus/0/1", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.post("/Direction/LEDA/0", None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(s.post("/SetOutputOn/Volume/2/0", None).await.0, StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test(flavor = "multi_thread")]
async fn script_owned_resources_report_who_controls_them() {
    let s = Stack::new();
    let (st, e) = s.post("/SetOutputOn/Stir/1/0", None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(e["error"]["kind"], "resource_busy");
    assert_eq!(e["error"]["resource"], "stir");
    assert_eq!(e["error"]["owner"], "script:cycle");
    // ... and the status terminal says so.
    let (_, d) = s.get("/getSysdata/").await;
    let t = d["Terminal"]["text"].as_str().unwrap();
    assert!(t.contains("controlled by script:cycle"), "{t}");
    // Pump 1 and 2 belong to the cycle script too.
    assert_eq!(s.post("/SetOutputTarget/Pump1/0/0.1", None).await.0, StatusCode::NO_CONTENT); // only remembered
    assert_eq!(s.post("/SetOutputOn/Pump1/1/0", None).await.0, StatusCode::CONFLICT);
}

#[tokio::test(flavor = "multi_thread")]
async fn thermostat_and_turbidostat_controls() {
    let s = Stack::new();
    assert_eq!(s.post("/SetOutputTarget/Thermostat/0/32.5", None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(s.a.value("thermostat.target"), Value::Float(32.5));
    // Above the safety cap the reactor refuses; the user sees why.
    let (st, e) = s.post("/SetOutputTarget/Thermostat/0/45", None).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::BAD_REQUEST, "out_of_range"));
    let (_, d) = s.get("/getSysdata/").await;
    assert!(d["Terminal"]["text"].as_str().unwrap().contains("out of range"));

    // Thermostat switch = thermostat.enabled.
    s.post("/SetOutputOn/Thermostat/2/0", None).await;
    assert_eq!(s.a.value("thermostat.enabled"), Value::Bool(false));
    assert_eq!(s.get("/getSysdata/").await.1["Thermostat"]["ON"], 0);
    s.post("/SetOutputOn/Thermostat/1/0", None).await;
    assert_eq!(s.a.value("thermostat.enabled"), Value::Bool(true));

    // Turbidostat: target, volume, regulate switch = cycle.mode.
    s.post("/SetOutputTarget/OD/0/0.8", None).await;
    assert_eq!(s.a.value("cycle.od_target"), Value::Float(0.8));
    s.post("/SetOutputTarget/Volume/0/25", None).await;
    assert_eq!(s.a.value("cycle.volume_ml"), Value::Float(25.0));
    s.post("/SetOutputOn/OD/2/0", None).await;
    assert_eq!(s.a.value("cycle.mode"), Value::String("off".into()));
    assert_eq!(s.get("/getSysdata/").await.1["OD"]["ON"], 0);
    s.post("/SetOutputOn/OD/2/0", None).await;
    assert_eq!(s.a.value("cycle.mode"), Value::String("turbidostat".into()));
    s.post("/SetOutputOn/Zigzag/1/0", None).await;
    assert_eq!(s.a.value("cycle.zigzag"), Value::Bool(true));
    assert_eq!(s.get("/getSysdata/").await.1["Zigzag"]["ON"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_measurements_show_up() {
    let s = Stack::new();
    assert_eq!(s.post("/MeasureTemp/IR/0", None).await.0, StatusCode::NO_CONTENT);
    let (_, d) = s.get("/getSysdata/").await;
    // The manual reading (35.5) is newer than the sensor variable (never updated).
    assert_eq!(d["ThermometerIR"]["current"], 35.5);
    assert_eq!(d["ThermometerInternal"]["current"], 31.0);
    assert_eq!(d["ThermometerExternal"]["current"], 22.0);
    // A variable updated after the measurement wins again.
    s.a.set_value("temp.ir", Value::Float(36.9), i64::MAX / 2);
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["ThermometerIR"]["current"], 36.9);

    assert_eq!(s.post("/MeasureOD/0", None).await.0, StatusCode::NO_CONTENT);
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!((d["OD"]["current"].clone(), d["OD0"]["raw"].clone()), (json!(0.75), json!(30000.0)));

    assert_eq!(s.post("/GetSpectrum/x10/0", None).await.0, StatusCode::NO_CONTENT);
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["AS7341"]["spectrum"]["nm410"], 100.0);
    assert_eq!(d["AS7341"]["spectrum"]["CLEAR"], 900.0);
    assert!(s.a.log().iter().any(|l| l.contains("gain: 10") && l.contains("steps: 255")));
    assert_eq!(s.post("/GetSpectrum/bogus/0", None).await.0, StatusCode::BAD_REQUEST);

    assert_eq!(s.post("/CalibrateOD/OD0/0/41000/0.5", None).await.0, StatusCode::NO_CONTENT);
    assert!(s.a.log().iter().any(|l| l.contains("calibrate") && l.contains("actual_od: 0.5") && l.contains("41000")));
    s.post("/CalibrateOD/OD0/0/41000/-1", None).await;
    assert!(s.a.log().iter().any(|l| l.contains("actual_od: 0.0")));
    assert_eq!(s.post("/CalibrateOD/XX/0/1/1", None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn fluorescence_settings_and_measurement() {
    let s = Stack::new();
    // FP2 on (legacy: the same call toggles).
    let (st, _) = s.post("/SetFPMeasurement/FP2/LEDD/CLEAR/nm510/OFF/x10", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["FP2"]["ON"], 1);
    assert_eq!(d["FP2"]["Emit1Band"], "nm510");
    assert_eq!(d["FP2"]["Emit2Band"], "OFF");
    assert_eq!(d["FP1"]["ON"], 0);
    s.post("/MeasureFP/0", None).await;
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["FP2"]["Base"], 1000.0);
    assert_eq!(d["FP2"]["Emit1"], 0.25);
    assert_eq!(d["FP2"]["Emit2"], 0.0);
    assert!(s.a.log().iter().any(|l| l.contains("Fp") && l.contains("Led(D)") && l.contains("Nm510")), "{:?}", s.a.log());
    // Off again.
    s.post("/SetFPMeasurement/FP2/LEDD/CLEAR/nm510/OFF/x10", None).await;
    assert_eq!(s.get("/getSysdata/").await.1["FP2"]["ON"], 0);
    assert_eq!(s.post("/SetFPMeasurement/FP9/a/b/c/d/x1", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.post("/SetFPMeasurement/FP1/LEDD/CLEAR/nm510/nm550/high", None).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_reset_scan_and_unsupported() {
    let s = Stack::new();
    s.a.st.lock().unwrap().alerts = vec!["alert one".into()];
    s.post("/SetOutputOn/Stir/1/0", None).await; // adds an error line
    let (_, d) = s.get("/getSysdata/").await;
    let t = d["Terminal"]["text"].as_str().unwrap().to_string();
    assert!(t.contains("alert one") && t.contains("</br>"));
    s.post("/ClearTerminal/0", None).await;
    let (_, d) = s.get("/getSysdata/").await;
    let t = d["Terminal"]["text"].as_str().unwrap();
    assert!(t.contains("Terminal Cleared") && !t.contains("alert one") && !t.contains("controlled"), "{t}");

    assert_eq!(s.post("/scanDevices/all", None).await.0, StatusCode::NO_CONTENT);
    assert!(s.sup.calls().contains(&"rescan".to_string()));

    // Reset releases every manually held resource (18 raw namespaces) and forgets UI state.
    s.post("/SetOutputTarget/LEDA/0/0.9", None).await;
    assert_eq!(s.post("/ExperimentReset", None).await.0, StatusCode::NO_CONTENT);
    let rel: Vec<String> = s.a.log().into_iter().filter(|l| l.starts_with("release ")).collect();
    assert_eq!(rel.len(), 18, "{rel:?}");
    assert!(rel.contains(&"release heater".to_string()) && rel.contains(&"release led_v".to_string()));
    assert_eq!(s.get("/getSysdata/").await.1["LEDA"]["target"], 0.1);

    for uri in ["/SetCustom/C1/1", "/SetLightActuation/LEDD", "/CharacteriseDevice/0/C1"] {
        let (st, e) = s.post(uri, None).await;
        assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::NOT_IMPLEMENTED, "unsupported"), "{uri}");
    }
}

/// The Done criterion: with the legacy UI on the stack, a standard experiment
/// can be created, started, adjusted, stopped and ended, and the time-confirm
/// flow works (the UI additions use `/api/v1` for create/end/confirm).
#[tokio::test(flavor = "multi_thread")]
async fn standard_experiment_through_the_legacy_ui() {
    let s = Stack::with_time(unconfirmed());

    // 1. The banner data says the clock is not confirmed.
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["Chibio"]["clock"]["trusted"], false);

    // 2. Start without an experiment: the UI gets "no_experiment" and opens the create dialog.
    let (st, e) = s.post("/Experiment/1/0", None).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::CONFLICT, "no_experiment"));

    // 3. The dialog creates the experiment and confirms the time in one request.
    let (st, e) = s.post("/api/v1/experiments", Some(json!({"name": "Legacy run", "confirm_time": NOW}))).await;
    assert_eq!(st, StatusCode::CREATED, "{e}");
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["Chibio"]["clock"]["trusted"], true);
    assert_eq!(d["Chibio"]["experiment"]["name"], "Legacy run");
    assert_eq!(d["Experiment"]["startTime"], "2026-12-08 15:30:00");

    // 4. Start (legacy button), adjust, check state.
    assert_eq!(s.post("/Experiment/1/0", None).await.0, StatusCode::NO_CONTENT);
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["Experiment"]["ON"], 1);
    s.post("/SetOutputTarget/Thermostat/0/34", None).await;
    s.post("/SetOutputTarget/OD/0/0.7", None).await;
    assert_eq!(s.a.value("thermostat.target"), Value::Float(34.0));
    assert_eq!(s.a.value("cycle.od_target"), Value::Float(0.7));
    // The other reactor is independent.
    let (_, d) = s.post_and_get_sysdata("/changeDevice/M2").await;
    assert_eq!(d["Experiment"]["ON"], 0);
    s.post("/changeDevice/M0", None).await;

    // 5. Stop, then end the experiment from the UI addition.
    assert_eq!(s.post("/Experiment/0/0", None).await.0, StatusCode::NO_CONTENT);
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["Experiment"]["ON"], 0);
    let (st, _) = s.post("/api/v1/experiments/current/end", None).await;
    assert_eq!(st, StatusCode::OK);
    let (_, d) = s.get("/getSysdata/").await;
    assert_eq!(d["Chibio"]["experiment"], Json::Null);
    assert_eq!(d["Experiment"]["startTime"], " Waiting ");
}

impl Stack {
    async fn post_and_get_sysdata(&self, uri: &str) -> (StatusCode, Json) {
        let (st, _) = self.post(uri, None).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        self.get("/getSysdata/").await
    }
}
