//! `/api/v2` against fake supervisor and reactor processes on real RPC sockets.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn health_and_reactors() {
    let s = Stack::new();
    let (st, h) = s.get("/api/v2/health").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h["time"]["trust"], "synced");
    assert_eq!(h["reactors"].as_array().unwrap().len(), 2);

    let (st, list) = s.get("/api/v2/reactors").await;
    assert_eq!(st, StatusCode::OK);
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["device_id"], A);
    assert_eq!(list[0]["slot"], "M0");
    assert_eq!(list[0]["status"]["run_state"]["state"], "idle");
    assert_eq!(list[0]["status"]["scripts"][0]["name"], "thermostat");
    assert!(list[0]["status_error"].is_null());
    assert_eq!(list[1]["slot"], "M2");

    let (st, one) = s.get(&format!("/api/v2/reactors/{B}")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(one["device_id"], B);
    assert_eq!(one["status"]["joined"], false);

    let (st, e) = s.get("/api/v2/reactors/9999").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(e["error"]["kind"], "not_found");
    let (st, e) = s.get("/api/v2/reactors/bad%20id").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(e["error"]["kind"], "invalid_argument");

    let (st, e) = s.get("/api/v2/nope").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(e["error"]["kind"], "not_found");
}

#[tokio::test(flavor = "multi_thread")]
async fn reactor_process_down_is_reported_not_fatal() {
    let s = Stack::new();
    // Point the supervisor's entry for B at a socket nobody serves.
    s.sup.st.lock().unwrap().entries[1].socket = s.dir.path().join("nobody.sock").to_string_lossy().into_owned();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await; // entry cache TTL
    let (st, list) = s.get("/api/v2/reactors").await;
    assert_eq!(st, StatusCode::OK);
    assert!(list[0]["status"].is_object());
    assert!(list[1]["status"].is_null());
    assert_eq!(list[1]["status_error"]["kind"], "unavailable");
    let (st, e) = s.get(&format!("/api/v2/reactors/{B}/variables")).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(e["error"]["kind"], "unavailable");
}

#[tokio::test(flavor = "multi_thread")]
async fn variables_with_metadata_and_owners() {
    let s = Stack::new();
    let (st, v) = s.get(&format!("/api/v2/reactors/{A}/variables")).await;
    assert_eq!(st, StatusCode::OK);
    let vars = v["vars"].as_array().unwrap();
    let find = |n: &str| vars.iter().find(|e| e["meta"]["name"] == n).unwrap().clone();
    let t = find("thermostat.target");
    assert_eq!(t["value"], 37.0);
    assert_eq!(t["meta"]["owner"], "script:thermostat");
    assert_eq!(t["meta"]["kind"], "exported");
    assert_eq!(t["meta"]["type"], "float");
    assert_eq!(find("led_a.level")["meta"]["owner"], "none");
    assert_eq!(find("temp.ir")["meta"]["owner"], "runtime");
}

#[tokio::test(flavor = "multi_thread")]
async fn set_variable_and_error_mapping() {
    let s = Stack::new();
    let url = |n: &str| format!("/api/v2/reactors/{A}/variables/{n}");

    // Raw variables are written with manual_set only (B8; tests/stream.rs).
    let (st, e) = s.put(&url("led_a.level"), json!({"value": 1})).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::FORBIDDEN, "read_only"));

    let (st, e) = s.put(&url("temp.ir"), json!({"value": 20.0})).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::FORBIDDEN, "read_only"));
    let (st, e) = s.put(&url("thermostat.target"), json!({"value": 40.0})).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::BAD_REQUEST, "out_of_range"));
    let (st, e) = s.put(&url("thermostat.enabled"), json!({"value": 3.5})).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::BAD_REQUEST, "type_mismatch"));
    let (st, e) = s.put(&url("nope.x"), json!({"value": 1})).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::NOT_FOUND, "unknown_variable"));
    let (st, _) = s.put(&url("Bad%20Name"), json!({"value": 1})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = s.put(&url("led_a.level"), json!({"valu": 1})).await;
    assert!(st.is_client_error());

    let (st, r) = s.put(&url("thermostat.target"), json!({"value": 34.5})).await;
    assert_eq!((st, &r["value"]), (StatusCode::OK, &json!(34.5)));
    assert_eq!(s.a.value("thermostat.target"), chibio_api::vars::Value::Float(34.5));
}

#[tokio::test(flavor = "multi_thread")]
async fn release_scripts_join_and_controllers() {
    let s = Stack::new();
    let r = |p: &str| format!("/api/v2/reactors/{A}/{p}");

    // Releasing is a safety action: any session may ask (it is a no-op for
    // what the session does not hold); a body without a session is refused.
    let (st, _) = s.post(&r("release/led_a"), Some(json!({"session": "s1"}))).await;
    assert_eq!(st, StatusCode::OK);
    assert!(s.a.log().contains(&"release s1 led_a".to_string()));
    let (st, _) = s.post(&r("release/led_a"), Some(json!({}))).await;
    assert!(st.is_client_error());

    let (st, sc) = s.get(&r("scripts")).await;
    assert_eq!((st, sc.as_array().unwrap().len()), (StatusCode::OK, 3));
    let (st, state) = s.get(&r("scripts/cycle/state")).await;
    assert_eq!((st, &state["cycles"]), (StatusCode::OK, &json!(3)));
    let (st, e) = s.get(&r("scripts/nope/state")).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::NOT_FOUND, "not_found"));

    // Joining needs an experiment.
    let (st, e) = s.post(&r("join"), None).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::CONFLICT, "no_experiment"));
    let (st, _) = s.post("/api/v2/experiments", Some(json!({"name": "e1"}))).await;
    assert_eq!(st, StatusCode::CREATED);
    // cycle without od_calibration is refused; a bad body too.
    let cfg = json!({"scripts": [{"name": "cycle", "source": {"kind": "library", "path": "std/cycle.rhai"}}]});
    let (st, e) = s.call("POST", &r("join"), Some(cfg)).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::BAD_REQUEST, "invalid_argument"));
    let (st, _) = s.call("POST", &r("join"), Some(json!({"scripts": 3}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // Empty body: the standard set; everything inactive.
    let (st, _) = s.post(&r("join"), None).await;
    assert_eq!(st, StatusCode::OK);
    let cfg = s.a.configured().unwrap();
    assert_eq!(cfg.scripts.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["thermostat", "od_calibration", "cycle"]);
    let (_, one) = s.get(&format!("/api/v2/reactors/{A}")).await;
    assert_eq!(one["status"]["run_state"]["state"], "joined");
    assert_eq!(one["status"]["joined"], true);
    assert!(one["status"]["scripts"].as_array().unwrap().iter().all(|x| x["state"]["state"] == "inactive"));
    let (st, e) = s.post(&r("join"), None).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::CONFLICT, "invalid_state"));

    // Controllers: the cycle refuses before calibration, with its own message.
    let (st, e) = s.post(&r("scripts/cycle/activate"), None).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(e["error"]["kind"], "script");
    assert!(e["error"]["message"].as_str().unwrap().contains("OD not calibrated"), "{e}");
    let (st, _) = s.post(&r("scripts/thermostat/activate"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s.a.owner("heater.duty").to_string(), "script:thermostat");
    let (st, _) = s.post(&r("scripts/nope/activate"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = s.post(&r("scripts/thermostat/deactivate"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s.a.owner("heater.duty").to_string(), "none");
    let (st, _) = s.post(&r("all_off"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(s.a.log().contains(&"all_off".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn names_history_records() {
    let s = Stack::new();
    // Naming needs an experiment.
    let (st, e) = s.put(&format!("/api/v2/reactors/{A}/name"), json!({"name": "R1"})).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::CONFLICT, "no_experiment"));
    s.post("/api/v2/experiments", Some(json!({"name": "e"}))).await;
    let (st, _) = s.put(&format!("/api/v2/reactors/{A}/name"), json!({"name": "R1"})).await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (_, one) = s.get(&format!("/api/v2/reactors/{A}")).await;
    assert_eq!(one["name"], "R1");
    let (st, _) = s.put(&format!("/api/v2/reactors/{A}/name"), json!({"name": null})).await;
    assert_eq!(st, StatusCode::OK);

    let (st, h) = s.get(&format!("/api/v2/reactors/{A}/history")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(h["points"].as_array().unwrap().len(), 3);
    assert_eq!(h["points"][1]["values"]["cycle.od"], 0.2);
    let (_, h) = s.get(&format!("/api/v2/reactors/{A}/history?since_t_exp=60&names=cycle.od,temp.ir")).await;
    assert_eq!(h["points"].as_array().unwrap().len(), 1);
    let q = s.a.st.lock().unwrap().last_history.clone().unwrap();
    assert_eq!(q.since_t_exp, Some(60.0));
    assert_eq!(q.names, Some(vec!["cycle.od".to_string(), "temp.ir".to_string()]));

    let (st, r) = s.get(&format!("/api/v2/reactors/{A}/records?after_seq=2&limit=2")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r["last_seq"], 5);
    assert_eq!(r["records"].as_array().unwrap().len(), 2);
    assert_eq!(r["records"][0]["seq"], 3);
    assert_eq!(r["records"][0]["kind"], "sample");
    // Without after_seq: the latest `limit` records, found by asking for last_seq first
    // (never an old after_seq, which would make the reactor read the packet files).
    s.a.st.lock().unwrap().record_queries.clear();
    let (st, r) = s.get(&format!("/api/v2/reactors/{A}/records?limit=2")).await;
    assert_eq!(st, StatusCode::OK);
    let seqs: Vec<u64> = r["records"].as_array().unwrap().iter().map(|x| x["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, [4, 5]);
    let qs = s.a.st.lock().unwrap().record_queries.clone();
    assert_eq!(qs.len(), 2);
    assert_eq!(qs[0].limit, 1); // the probe: served from the reactor's in-memory tail
    assert_eq!(qs[1].after_seq, 3);
    let (_, r) = s.get(&format!("/api/v2/reactors/{A}/records")).await; // default limit 200: everything there is
    assert_eq!(r["records"].as_array().unwrap().len(), 5);
    // limit is clamped to 1..=1000
    s.get(&format!("/api/v2/reactors/{A}/records?limit=100000")).await;
    assert_eq!(s.a.st.lock().unwrap().last_records.clone().unwrap().limit, 1000);
}

#[tokio::test(flavor = "multi_thread")]
async fn measurements_and_calibration() {
    let s = Stack::new();
    let m = format!("/api/v2/reactors/{A}/measure");
    let (st, r) = s.post(&m, Some(json!({"kind": "temperatures"}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r["temperatures"]["ir"], 35.5);
    let (_, r) = s.post(&m, Some(json!({"kind": "od", "n": 4}))).await;
    assert_eq!((r["od"].clone(), r["raw"].clone()), (json!(0.75), json!(30000.0)));
    let (_, r) = s
        .post(&m, Some(json!({"kind": "spectrum", "request": {"bands": ["nm410", "CLEAR"], "gain": 10, "steps": 255}})))
        .await;
    assert_eq!(r["spectrum"]["readings"][1]["band"], "CLEAR");
    let (_, r) = s.post(&m, Some(json!({"kind": "fp", "led": "LEDD", "bands": ["CLEAR", "nm510"], "gain": 10}))).await;
    assert_eq!(r["emit"], json!([0.25]));
    let (st, _) = s.post(&m, Some(json!({"kind": "bogus"}))).await;
    assert!(st.is_client_error());

    // The one-shot calibration is gone (UI-BACKEND.md B2).
    let (st, _) = s.post(&format!("/api/v2/reactors/{A}/calibrate_od"), Some(json!({"actual_od": 0.5}))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn supervisor_actions() {
    let s = Stack::new();
    let (st, _) = s.post("/api/v2/rescan", None).await;
    assert_eq!(st, StatusCode::OK);
    for what in ["restart", "reset_fault", "reset_heater_lock"] {
        let (st, _) = s.post(&format!("/api/v2/reactors/{A}/{what}"), None).await;
        assert_eq!(st, StatusCode::OK, "{what}");
    }
    let calls = s.sup.calls();
    for c in ["rescan".to_string(), format!("restart {A}"), format!("reset_fault {A}"), format!("reset_heater_lock {A}")] {
        assert!(calls.contains(&c), "{c} in {calls:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn time_confirmation_and_experiment_flow() {
    let s = Stack::with_time(unconfirmed());
    let (st, t) = s.get("/api/v2/time").await;
    assert_eq!((st, t["trust"].as_str().unwrap()), (StatusCode::OK, "unconfirmed"));
    assert!(t["unconfirmed_since"].is_i64());

    // The create dialog must confirm the time while the clock is unconfirmed.
    let (st, e) = s.post("/api/v2/experiments", Some(json!({"name": "growth 1"}))).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::CONFLICT, "clock_unconfirmed"));

    // Implausible time is rejected by the supervisor.
    let (st, _) = s.post("/api/v2/time/confirm", Some(json!({"now": 5}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, t) = s.post("/api/v2/time/confirm", Some(json!({"now": NOW}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(t["trust"], "user_confirmed");
    assert_eq!(t["last_confirmation"][1], "user");
    let (_, t) = s.get("/api/v2/time").await;
    assert_eq!(t["trust"], "user_confirmed");
    assert!(s.sup.calls().contains(&format!("confirm_time {NOW}")));

    // No current experiment yet.
    let (st, c) = s.get("/api/v2/experiments/current").await;
    assert_eq!((st, c), (StatusCode::OK, json!(null)));

    let (st, e) = s.post("/api/v2/experiments", Some(json!({"name": "growth 1"}))).await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(e["name"], "growth 1");
    assert_eq!(e["current"], true);
    assert_eq!(e["folder"], "2026-12-08T15-30-00_growth 1");
    let (_, c) = s.get("/api/v2/experiments/current").await;
    assert_eq!(c["name"], "growth 1");
    let (_, l) = s.get("/api/v2/experiments").await;
    assert_eq!(l.as_array().unwrap().len(), 1);

    // A second one is refused while one is current.
    let (st, e) = s.post("/api/v2/experiments", Some(json!({"name": "again"}))).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::CONFLICT, "experiment_active"));

    // A reactor joins; ending the experiment releases it.
    let (st, _) = s.post(&format!("/api/v2/reactors/{A}/join"), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, e) = s.post("/api/v2/experiments/current/end", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(e["ended"].is_i64());
    let (_, one) = s.get(&format!("/api/v2/reactors/{A}")).await;
    assert_eq!(one["status"]["run_state"]["state"], "idle");
    let (st, e) = s.post("/api/v2/experiments/current/end", None).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::CONFLICT, "no_experiment"));
    let (_, l) = s.get("/api/v2/experiments").await;
    assert_eq!(l.as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn create_experiment_with_time_in_one_step() {
    let s = Stack::with_time(unconfirmed());
    let (st, e) = s.post("/api/v2/experiments", Some(json!({"name": "x", "confirm_time": NOW}))).await;
    assert_eq!(st, StatusCode::CREATED, "{e}");
    let (_, t) = s.get("/api/v2/time").await;
    assert_eq!(t["trust"], "user_confirmed");
    let (st, e) = s.post("/api/v2/experiments", Some(json!({}))).await;
    assert!(st.is_client_error(), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn csv_export() {
    let s = Stack::new();
    let (st, _) = s.post("/api/v2/experiments/export", Some(json!({}))).await;
    assert_eq!(st, StatusCode::CONFLICT); // no experiment

    let (_, e) = s.post("/api/v2/experiments", Some(json!({"name": "csv"}))).await;
    let folder = e["folder"].as_str().unwrap().to_string();
    let exp_path = e["path"].as_str().unwrap().to_string();

    let (st, r) = s.post("/api/v2/experiments/export", Some(json!({"devices": [A]}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r["files"].as_array().unwrap().len(), 1);
    assert_eq!(r["rows"], 2);

    // Download one device's file, from "current" and by folder name.
    for f in ["current", folder.as_str()] {
        let uri = format!("/api/v2/experiments/{}/export.csv?device={A}", f.replace(' ', "%20"));
        let (st, h, body) = s.raw_h("GET", &uri, None).await;
        assert_eq!(st, StatusCode::OK, "{uri}");
        assert!(String::from_utf8(body).unwrap().starts_with("exp_time,od_measured"));
        assert!(h["content-type"].to_str().unwrap().starts_with("text/csv"));
        assert!(h["content-disposition"].to_str().unwrap().contains(&format!("{A}.csv")));
    }
    // Without a device two files come out: the client must choose.
    let (st, e) = s.get("/api/v2/experiments/current/export.csv").await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::BAD_REQUEST, "invalid_argument"));

    // Previously written files by name; no traversal; other kinds refused.
    let (st, _, body) = s.raw_h("GET", &format!("/api/v2/experiments/current/export/{B}.csv"), None).await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (st, _) = s.get("/api/v2/experiments/current/export/..%2F..%2Fsecret.csv").await;
    assert!(st.is_client_error());
    let (st, _) = s.get("/api/v2/experiments/current/export/passwd").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = s.get("/api/v2/experiments/current/export/missing.csv").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // Only files the supervisor names are served: a file that merely sits in the export folder is not.
    let planted = std::path::Path::new(&exp_path).join("export").join("planted.csv");
    std::fs::write(&planted, "x\n1\n").unwrap();
    let (st, _) = s.get("/api/v2/experiments/current/export/planted.csv").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = s.get("/api/v2/experiments/nonexistent/export.csv?device=1").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// More HTTP requests than the 32-in-flight RPC limit must all succeed
/// (the web service throttles per connection instead of letting the server reject).
#[tokio::test(flavor = "multi_thread")]
async fn many_concurrent_requests_stay_under_the_rpc_limit() {
    let s = Stack::new();
    s.a.st.lock().unwrap().delay = std::time::Duration::from_millis(30);
    let uri = format!("/api/v2/reactors/{A}/variables");
    let futs = (0..80).map(|_| s.get(&uri));
    let results = futures::future::join_all(futs).await;
    for (st, body) in results {
        assert_eq!(st, StatusCode::OK, "{body}");
    }
}

/// Ten slow requests hold every ordinary guard of the reactor connection:
/// "all off" still goes through at once (urgent lane).
#[tokio::test(flavor = "multi_thread")]
async fn stop_does_not_queue_behind_slow_requests() {
    let s = Stack::new();
    s.a.st.lock().unwrap().delay = std::time::Duration::from_millis(1500);
    let uri = format!("/api/v2/reactors/{A}/variables");
    let slow = futures::future::join_all((0..10).map(|_| s.get(&uri)));
    let stop = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let t0 = std::time::Instant::now();
        let r = s.post(&format!("/api/v2/reactors/{A}/all_off"), None).await;
        (r, t0.elapsed())
    };
    let (_, ((st, _), took)) = tokio::join!(slow, stop);
    assert_eq!(st, StatusCode::OK);
    assert!(took < std::time::Duration::from_millis(800), "stop took {took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn experiment_notes() {
    let s = Stack::new();
    let (st, e) = s.put("/api/v2/experiments/current/notes", json!({"notes": "x"})).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(e["error"]["kind"], "no_experiment");
    let (st, _) = s.post("/api/v2/experiments", Some(json!({"name": "n1"}))).await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, e) = s.put("/api/v2/experiments/current/notes", json!({"notes": "strain A, 37 °C"})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(e["notes"], "strain A, 37 °C");
    let (_, cur) = s.get("/api/v2/experiments/current").await;
    assert_eq!(cur["notes"], "strain A, 37 °C");
    // After the end, by folder.
    let folder = cur["folder"].as_str().unwrap().to_string();
    s.post("/api/v2/experiments/current/end", None).await;
    let (st, e) = s.put(&format!("/api/v2/experiments/{folder}/notes"), json!({"notes": "done"})).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert_eq!(e["notes"], "done");
    let (st, _) = s.put("/api/v2/experiments/nope/notes", json!({"notes": ""})).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = s.put(&format!("/api/v2/experiments/{folder}/notes"), json!({"notes": "x".repeat(70_000)})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn record_filters_and_backward_paging_reach_the_reactor() {
    let s = Stack::new();
    let (st, _) = s.get(&format!("/api/v2/reactors/{A}/records?before_seq=0&limit=50&kinds=event&events=script_failed,start&sources=runtime")).await;
    assert_eq!(st, StatusCode::OK);
    let q = s.a.st.lock().unwrap().last_records.clone().unwrap();
    assert_eq!(q.before_seq, Some(0));
    assert_eq!(q.limit, 50);
    assert_eq!(q.filter.kinds, vec!["event"]);
    assert_eq!(q.filter.events, vec!["script_failed", "start"]);
    assert_eq!(q.filter.sources, vec!["runtime"]);
    let (st, _) = s.get(&format!("/api/v2/reactors/{A}/records?before_seq=10&after_seq=3")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn history_range_arguments_and_missing_database() {
    let s = Stack::new();
    s.post("/api/v2/experiments", Some(json!({"name": "h"}))).await;
    let (st, _) = s.get(&format!("/api/v2/experiments/current/history?device={A}&names=&from=0&to=10")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = s.get(&format!("/api/v2/experiments/current/history?device={A}&names=cycle.od&from=10&to=0")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // The fake experiment has no database file.
    let (st, e) = s.get(&format!("/api/v2/experiments/current/history?device={A}&names=cycle.od&from=0&to=10")).await;
    assert!(st.is_client_error() || st.is_server_error(), "{st}");
    assert!(e["error"]["kind"].is_string(), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_control_needs_a_live_connection() {
    let s = Stack::new();
    let (st, e) = s.put(&format!("/api/v2/reactors/{A}/manual/led_a.level"), json!({"session": "nobody", "value": 1})).await;
    assert_eq!((st, e["error"]["kind"].as_str().unwrap()), (StatusCode::CONFLICT, "no_session"));
    let (st, _) = s.put(&format!("/api/v2/reactors/{A}/manual/led_a.level"), json!({"session": "bad id!", "value": 1})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(!s.a.log().iter().any(|l| l.starts_with("manual_set")));
}

#[tokio::test(flavor = "multi_thread")]
async fn library_and_validation() {
    let s = Stack::new();
    let (st, lib) = s.get(&format!("/api/v2/reactors/{A}/library")).await;
    assert_eq!(st, StatusCode::OK);
    let cycle = lib.as_array().unwrap().iter().find(|l| l["name"] == "cycle").unwrap();
    assert_eq!(cycle["path"], "std/cycle.rhai");
    assert_eq!(cycle["needs"], json!(["od_calibration"]));
    let declared = |k: &str| cycle[k].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(declared("options").contains(&"cycle.mode".to_string()), "{:?}", declared("options"));
    assert!(declared("exports").contains(&"cycle.od".to_string()), "{:?}", declared("exports"));

    let v = format!("/api/v2/reactors/{A}/validate");
    let (st, c) = s.post(&v, None).await;
    assert_eq!((st, c["errors"].as_array().unwrap().len()), (StatusCode::OK, 0), "{c}");
    let cfg = json!({"scripts": [{"name": "cycle", "source": {"kind": "library", "path": "std/cycle.rhai"}}]});
    let (st, c) = s.call("POST", &v, Some(cfg)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(c["errors"][0]["script"], "cycle");
    let (st, _) = s.call("POST", &v, Some(json!({"scripts": 1}))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}
