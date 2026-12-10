//! `/api/v2/stream`, `/api/v2/state` and the reactor aggregate against fake
//! supervisor and reactor processes.

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use chibio_api::control::ExperimentRef;
use chibio_api::vars::Value;
use common::*;

const WAIT: Duration = Duration::from_secs(3);

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_then_deltas() {
    let s = Stack::new();
    let mut c = Sse::open(&s, "/api/v2/stream").await;
    let (ev, snap) = c.next(WAIT).await;
    assert_eq!(ev, "snapshot");
    assert_eq!(snap["health"]["time"]["trust"], "synced");
    let r = &snap["reactors"][A];
    assert_eq!(r["entry"]["slot"], "M0");
    assert_eq!(r["status"]["device_id"], A);
    assert!(r["vars"]["vars"].as_array().unwrap().len() > 10);
    assert_eq!(r["updates"].as_array().unwrap().len(), 5);
    assert_eq!(r["last_seq"], 5);
    assert!(snap["reactors"][B].is_object());
    let t0 = snap["tick"].as_u64().unwrap();

    // A changed value arrives as a `values` delta with only that variable.
    s.a.set_value("hw.temp.ir", Value::Float(37.5), 1_796_743_900_000);
    let d = c.next_named("values", WAIT).await;
    assert_eq!(d["device"], A);
    assert!(d["tick"].as_u64().unwrap() > t0);
    let vals = d["values"].as_object().unwrap();
    assert_eq!(vals.len(), 1, "{vals:?}");
    assert_eq!(vals["hw.temp.ir"]["value"], 37.5);

    // New values arrive once, in order, as variable updates.
    s.a.st.lock().unwrap().rec_last = 8;
    let d = c.next_named("updates", WAIT).await;
    assert_eq!(d["device"], A);
    assert_eq!(d["last_seq"], 8);
    assert_eq!(d["reset"], false);
    assert_eq!(d["updates"][0]["name"], "od.value");
    let seqs: Vec<u64> = d["updates"].as_array().unwrap().iter().map(|r| r["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, vec![6, 7, 8]);
    // No repeat of them in the next ticks.
    for _ in 0..5 {
        let (ev, d) = c.next(WAIT).await;
        assert!(ev != "updates", "{ev} {d}");
    }

    // Every tick has a clock event.
    let d = c.next_named("clock", WAIT).await;
    assert!(d["now"].is_number());
}

#[tokio::test(flavor = "multi_thread")]
async fn unchanged_state_sends_only_clock() {
    let s = Stack::new();
    let mut c = Sse::open(&s, "/api/v2/stream").await;
    assert_eq!(c.next(WAIT).await.0, "snapshot");
    for _ in 0..6 {
        let (ev, d) = c.next(WAIT).await;
        assert_eq!(ev, "clock", "{d}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_reset_at_new_experiment() {
    let s = Stack::new();
    let mut c = Sse::open(&s, "/api/v2/stream").await;
    c.next_named("snapshot", WAIT).await;
    {
        // A new experiment: another folder, and `seq` starts again.
        let mut st = s.a.st.lock().unwrap();
        st.experiment = Some(ExperimentRef { folder: "next".into(), path: "/x/next".into(), name: "next".into() });
        st.rec_last = 2;
    }
    let d = c.next_named("updates", WAIT).await;
    assert_eq!(d["reset"], true);
    assert_eq!(d["updates"].as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_poll_per_tick_however_many_subscribers() {
    let s = Stack::new();
    let mut clients = vec![];
    for _ in 0..5 {
        clients.push(Sse::open(&s, "/api/v2/stream").await);
    }
    for c in &mut clients {
        c.next_named("snapshot", WAIT).await;
    }
    let before = s.a.st.lock().unwrap().status_calls;
    // Ten ticks (100 ms each), all clients reading.
    for _ in 0..10 {
        for c in &mut clients {
            c.next_named("clock", WAIT).await;
        }
    }
    let calls = s.a.st.lock().unwrap().status_calls - before;
    assert!((9..=12).contains(&calls), "{calls} status calls for 10 ticks and 5 clients");
}

#[tokio::test(flavor = "multi_thread")]
async fn poller_stops_without_subscribers_and_restarts() {
    let s = Stack::new();
    let mut c = Sse::open(&s, "/api/v2/stream").await;
    c.next_named("snapshot", WAIT).await;
    assert!(s.state.hub.polling());
    drop(c);
    let t = tokio::time::Instant::now();
    while s.state.hub.polling() {
        assert!(t.elapsed() < WAIT, "poller still running");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let calls = s.a.st.lock().unwrap().status_calls;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(s.a.st.lock().unwrap().status_calls, calls, "no polling without subscribers");

    // A new client gets fresh state.
    s.a.set_value("hw.temp.ir", Value::Float(33.0), 1_796_743_900_000);
    let mut c = Sse::open(&s, "/api/v2/stream").await;
    let snap = c.next_named("snapshot", WAIT).await;
    let ir = snap["reactors"][A]["vars"]["vars"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["meta"]["name"] == "hw.temp.ir")
        .unwrap()["value"]
        .clone();
    assert_eq!(ir, 33.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reactor_process_down_is_reported_and_gone_reactors_announced() {
    let s = Stack::new();
    let mut c = Sse::open(&s, "/api/v2/stream").await;
    c.next_named("snapshot", WAIT).await;
    s.sup.st.lock().unwrap().entries[1].socket = s.dir.path().join("nobody.sock").to_string_lossy().into_owned();
    let d = loop {
        let d = c.next_named("reactor", WAIT).await;
        if d["device"] == B {
            break d;
        }
    };
    assert!(d["status"].is_null());
    assert_eq!(d["status_error"]["kind"], "unavailable");
    // The other reactor keeps working.
    s.a.set_value("hw.temp.ir", Value::Float(31.0), 1_796_743_900_000);
    assert_eq!(c.next_named("values", WAIT).await["device"], A);

    s.sup.st.lock().unwrap().entries.remove(1);
    let d = c.next_named("gone", WAIT).await;
    assert_eq!(d["device"], B);
}

#[tokio::test(flavor = "multi_thread")]
async fn state_without_stream() {
    let s = Stack::new();
    let (st, snap) = s.get("/api/v2/state").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(snap["reactors"][B]["entry"]["slot"], "M2");
    assert_eq!(snap["reactors"][A]["last_seq"], 5);
    assert!(!s.state.hub.polling(), "a one-off state does not start the poller");
}

#[tokio::test(flavor = "multi_thread")]
async fn reactor_aggregate() {
    let s = Stack::new();
    let (st, r) = s.get(&format!("/api/v2/reactors/{A}")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r["device_id"], A);
    assert_eq!(r["status"]["device_id"], A);
    assert!(r["variables"]["vars"].as_array().unwrap().len() > 10);

    s.sup.st.lock().unwrap().entries[1].socket = s.dir.path().join("nobody.sock").to_string_lossy().into_owned();
    tokio::time::sleep(Duration::from_millis(1100)).await; // entry cache TTL
    let (st, r) = s.get(&format!("/api/v2/reactors/{B}")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(r["status_error"]["kind"], "unavailable");
    assert!(r["variables"].is_null());
}

/// Manual control: the stream's session writes raw variables, is renewed
/// while the connection is open (with `manual` events telling what it holds)
/// and no longer once it is closed.
#[tokio::test(flavor = "multi_thread")]
async fn manual_session_per_connection() {
    let s = Stack::new();
    let mut c = Sse::open(&s, "/api/v2/stream").await;
    assert!(c.session.starts_with("web-"), "{}", c.session);
    let url = |n: &str| format!("/api/v2/reactors/{A}/manual/{n}");

    // A free raw resource; Int coerces to Float; the session owns it.
    let (st, r) = s.put(&url("hw.led_a.level"), serde_json::json!({"session": c.session, "value": 1})).await;
    assert_eq!(st, StatusCode::OK, "{r}");
    assert_eq!(r, serde_json::json!({"name": "hw.led_a.level", "value": 1.0}));
    assert_eq!(s.a.owner("hw.led_a.level").to_string(), format!("manual:{}", c.session));

    // A script's resource: "controlled by script:chemostat"; a non-raw variable: invalid.
    let (st, e) = s.put(&url("hw.stir.level"), serde_json::json!({"session": c.session, "value": 0.5})).await;
    assert_eq!((st, e["error"]["owner"].as_str().unwrap()), (StatusCode::CONFLICT, "script:chemostat"));
    let (st, _) = s.put(&url("thermostat.target"), serde_json::json!({"session": c.session, "value": 30})).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Another connection's session cannot take it.
    let other = Sse::open(&s, "/api/v2/stream").await;
    assert_ne!(other.session, c.session);
    let (st, e) = s.put(&url("hw.led_a.level"), serde_json::json!({"session": other.session, "value": 0.5})).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    drop(other);

    // Renewed while open; the page is told what the session holds.
    // (A renewal may run between registering the session and the write
    // landing: wait for one that reports the output.)
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    loop {
        let m = c.next_named("manual", deadline.saturating_duration_since(tokio::time::Instant::now())).await;
        assert_eq!(m["device"], A);
        if m["held"] == serde_json::json!(["led_a"]) {
            break;
        }
    }
    let ka = format!("keepalive {}", c.session);
    assert!(s.a.log().contains(&ka));

    // Release (with the session).
    let (st, _) = s.post(&format!("/api/v2/reactors/{A}/release/led_a"), Some(serde_json::json!({"session": c.session}))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s.a.owner("hw.led_a.level").to_string(), "none");

    // Closed: no more renewals, and the session can no longer write.
    let session = c.session.clone();
    drop(c);
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let n = s.a.log().iter().filter(|l| **l == ka).count();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(s.a.log().iter().filter(|l| **l == ka).count(), n, "renewed after the connection closed");
    let (st, _) = s.put(&url("hw.led_a.level"), serde_json::json!({"session": session, "value": 1})).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(s.state.sessions.len(), 0);
}
