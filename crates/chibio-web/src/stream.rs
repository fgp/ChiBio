//! The live stream (`GET /api/v2/stream`, docs/UI-REDESIGN.md §5.1) and the
//! state snapshot it starts from (`GET /api/v2/state`).
//!
//! **One poller for all browsers.** The first subscriber starts a poller
//! task; it polls the supervisor (`health`) and every reactor process
//! (`status`, `variables`, new variable `updates`) once per interval, keeps the
//! current state, and broadcasts what changed. When the last subscriber is
//! gone the poller stops and forgets its state, so the next one starts from
//! fresh data. However many browsers are connected, the backend sees one
//! set of calls per tick.
//!
//! **Protocol** (Server-Sent Events; every `data` is JSON with a `tick`):
//!
//! | `event` | `data` |
//! |---|---|
//! | `snapshot` | the whole state ([`Snapshot`]): first message, and again after a resync |
//! | `system` | `{tick, health, error}` — supervisor health, when it changed |
//! | `reactor` | `{tick, device, entry, status, status_error}` — when it changed |
//! | `vars` | `{tick, device, vars}` — full variable snapshot (metadata changed) |
//! | `values` | `{tick, device, version, values: {name: {value, updated}}}` — changed values only |
//! | `updates` | `{tick, device, updates: [{seq, t_exp, t_tentative, name, value}], last_seq, reset}` — new recorded values in `seq` order (UI-BACKEND.md B9); they continue a history whose `last_seq` is below theirs; `reset`: start again (new experiment, or the poller fell behind the reactor's tail): drop the old ones and reload the history |
//! | `gone` | `{tick, device}` — the reactor left the supervisor's list |
//! | `clock` | `{tick, now, t_exp: {device: s}}` — every tick: the fast-moving numbers |
//!
//! `system` and `reactor` are compared without their counters and clocks
//! (uptimes, `time.now`, `t_exp`, watchdog kicks, …) and are sent at least
//! every [`REFRESH`] anyway; `clock` carries `now` and `t_exp` every tick.
//!
//! A client that falls behind (the broadcast buffer overflowed) gets a new
//! `snapshot`; messages with a `tick` up to the snapshot's are then skipped,
//! so nothing is applied twice.

use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use chibio_api::control::{ControlError, ReactorEntry, ReactorStatus, RecordQuery, SystemHealth, VariableUpdate};
use chibio_api::vars::{VarEntry, VarSnapshot};
use futures::Stream;
use futures::future::join_all;
use serde::Serialize;
use serde_json::{Value as Json_, json};
use tokio::sync::{broadcast, mpsc};

use crate::AppState;
use crate::backend::Backend;
use crate::error::ApiResult;

/// Default poll interval.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// `system` / `reactor` are re-sent at least this often.
pub const REFRESH: Duration = Duration::from_secs(10);
/// Recent variable updates kept per reactor (sent in the snapshot).
pub const RECENT_UPDATES: usize = 2000;
/// How many records back the updates start when a reactor is first seen.
const START_RECORDS: u64 = 300;
/// Broadcast buffer (messages); a slower client is resynced.
const BUFFER: usize = 256;
/// Most records examined per reactor and tick.
const RECORDS_PER_TICK: u32 = 1000;

/// One reactor in the state.
#[derive(Clone, Debug, Serialize)]
pub struct ReactorSnap {
    pub entry: ReactorEntry,
    pub status: Option<ReactorStatus>,
    pub status_error: Option<ControlError>,
    pub vars: Option<VarSnapshot>,
    /// The most recent variable updates (≤ [`RECENT_UPDATES`]), oldest first.
    pub updates: VecDeque<VariableUpdate>,
    /// The record `seq` the updates cover up to.
    pub last_seq: u64,
}

/// The whole state, as sent in a `snapshot` and by `GET /state`.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Snapshot {
    pub tick: u64,
    pub health: Option<SystemHealth>,
    pub health_error: Option<ControlError>,
    /// By device ID.
    pub reactors: BTreeMap<String, ReactorSnap>,
}

/// A broadcast message: SSE event name, its tick and its JSON data.
#[derive(Clone, Debug)]
struct Msg {
    event: &'static str,
    tick: u64,
    data: Arc<String>,
}

#[derive(Default)]
struct HubState {
    /// `Some` once the poller completed its first tick.
    snapshot: Option<Snapshot>,
    /// Poller bookkeeping (not sent).
    last_sent: BTreeMap<String, (Json_, Instant)>,
    running: bool,
}

/// The shared poller and its subscribers.
pub struct Hub {
    interval: Duration,
    tx: broadcast::Sender<Msg>,
    st: Mutex<HubState>,
}

impl Hub {
    pub fn new(interval: Duration) -> Self {
        let (tx, _) = broadcast::channel(BUFFER);
        Hub { interval, tx, st: Mutex::new(HubState::default()) }
    }

    /// Number of connected stream clients.
    pub fn subscribers(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Whether the poller task runs.
    pub fn polling(&self) -> bool {
        self.st.lock().unwrap().running
    }
}

// --- polling ---------------------------------------------------------------

/// Removes the fast-moving fields before comparing.
fn stable(mut v: Json_, volatile: &[&str]) -> Json_ {
    for p in volatile {
        strip(&mut v, &p.split('/').collect::<Vec<_>>());
    }
    v
}

fn strip(v: &mut Json_, path: &[&str]) {
    match (path, v) {
        ([last], Json_::Object(m)) => {
            m.remove(*last);
        }
        (["*", rest @ ..], Json_::Array(a)) => a.iter_mut().for_each(|x| strip(x, rest)),
        ([first, rest @ ..], Json_::Object(m)) => {
            if let Some(x) = m.get_mut(*first) {
                strip(x, rest)
            }
        }
        _ => {}
    }
}

const SYSTEM_VOLATILE: &[&str] = &[
    "supervisor_uptime_s",
    "time/now",
    "hal/uptime",
    "hal/watchdog/kicks",
    "hal/executors/*/busy_for",
    "hal/bus/transient_errors",
];
const REACTOR_VOLATILE: &[&str] = &[
    "status/t_exp",
    "status/last_checkpoint",
    "status/last_flushed_seq",
    "status/scripts/*/timers",
    "status/scripts/*/last_run",
];

/// What one reactor answered in one tick.
struct Polled {
    status: Result<ReactorStatus, ControlError>,
    vars: Option<VarSnapshot>,
    /// New variable updates, the `seq` they cover up to, and whether they
    /// start again (reset); `None` on error.
    updates: Option<(Vec<VariableUpdate>, u64, bool)>,
}

/// Updates from a little before the newest record (a reactor seen for the
/// first time, a new experiment, or the poller fell behind the tail).
async fn recent_updates(b: &Backend, socket: &str) -> Result<(Vec<VariableUpdate>, u64), ControlError> {
    let r = b.reactor_at(socket).await?;
    // `last_seq` only: an `after_seq` no record can have.
    let probe = r.records(RecordQuery { after_seq: u64::MAX - 1, limit: 1, ..Default::default() }).await?;
    let u = r.variable_updates(probe.last_seq.saturating_sub(START_RECORDS), vec![], RECORDS_PER_TICK).await?;
    Ok((u.updates, u.last_seq))
}

async fn poll_reactor(b: &Backend, e: &ReactorEntry, prev: Option<&ReactorSnap>) -> Polled {
    let r = match b.reactor_at(&e.socket).await {
        Ok(r) => r,
        Err(err) => return Polled { status: Err(err), vars: None, updates: None },
    };
    let status = r.status().await;
    if status.is_err() {
        return Polled { status, vars: None, updates: None };
    }
    let vars = r.variables().await.ok();
    let fresh = |b, socket| async move { recent_updates(b, socket).await.ok().map(|(v, l)| (v, l, true)) };
    // The experiment this reactor is in changed: its records are a new stream
    // (`seq` starts again), which `variable_updates(after_seq)` cannot tell.
    let folder = |s: &ReactorStatus| s.experiment.as_ref().map(|e| e.folder.clone());
    let new_stream = match (prev.and_then(|p| p.status.as_ref()), &status) {
        (Some(old), Ok(now)) => folder(old) != folder(now),
        _ => false,
    };
    let updates = match prev {
        Some(p) if !new_stream && (p.last_seq > 0 || p.status.is_some()) => {
            match r.variable_updates(p.last_seq, vec![], RECORDS_PER_TICK).await {
                // A new stream (new experiment) or records lost from the tail.
                Ok(u) if u.truncated || u.last_seq < p.last_seq => {
                    drop(r);
                    fresh(b, &e.socket).await
                }
                Ok(u) => Some((u.updates, u.last_seq, false)),
                Err(_) => None,
            }
        }
        _ => {
            drop(r);
            fresh(b, &e.socket).await
        }
    };
    Polled { status, vars, updates }
}

/// Polls everything once and folds it into `prev`; returns the new state and
/// the messages describing the change (data without `tick`, added later).
async fn poll(b: &Backend, prev: &Snapshot) -> (Snapshot, Vec<(&'static str, String, Json_)>) {
    let mut out: Vec<(&'static str, String, Json_)> = vec![];
    let mut next = Snapshot { tick: prev.tick + 1, ..Default::default() };
    let entries = match b.sup().await {
        Ok(s) => match s.health().await {
            Ok(h) => {
                b.remember_entries(&h.reactors);
                let entries = h.reactors.clone();
                next.health = Some(h);
                Some(entries)
            }
            Err(e) => {
                next.health_error = Some(e);
                None
            }
        },
        Err(e) => {
            next.health_error = Some(e);
            None
        }
    };
    out.push(("system", "system".into(), json!({"health": next.health, "error": next.health_error})));

    // Without the supervisor, keep the reactors we know (their sockets still work).
    let entries: Vec<ReactorEntry> =
        entries.unwrap_or_else(|| prev.reactors.values().map(|r| r.entry.clone()).collect());
    let polled = join_all(entries.iter().map(|e| poll_reactor(b, e, prev.reactors.get(e.device_id.as_str())))).await;

    for (e, p) in entries.into_iter().zip(polled) {
        let id = e.device_id.to_string();
        let old = prev.reactors.get(&id);
        let (status, status_error) = match p.status {
            Ok(s) => (Some(s), None),
            Err(err) => (None, Some(err)),
        };
        let mut snap = ReactorSnap {
            entry: e,
            status,
            status_error,
            vars: None,
            updates: old.map(|o| o.updates.clone()).unwrap_or_default(),
            last_seq: old.map_or(0, |o| o.last_seq),
        };
        out.push((
            "reactor",
            format!("reactor:{id}"),
            json!({"device": id, "entry": snap.entry, "status": snap.status, "status_error": snap.status_error}),
        ));

        // Variables: full when the set or metadata changed, else changed values.
        match (p.vars, old.and_then(|o| o.vars.as_ref())) {
            (Some(v), Some(ov)) if same_meta(&v.vars, &ov.vars) => {
                if v.version != ov.version || v.vars != ov.vars {
                    let values: serde_json::Map<String, Json_> = v
                        .vars
                        .iter()
                        .zip(&ov.vars)
                        .filter(|(a, b)| a.value != b.value || a.updated != b.updated)
                        .map(|(a, _)| (a.meta.name.to_string(), json!({"value": a.value, "updated": a.updated})))
                        .collect();
                    if !values.is_empty() {
                        out.push(("values", String::new(), json!({"device": id, "version": v.version, "values": values})));
                    }
                }
                snap.vars = Some(v);
            }
            (Some(v), _) => {
                out.push(("vars", String::new(), json!({"device": id, "vars": v})));
                snap.vars = Some(v);
            }
            // Unreachable this tick: keep the last known values.
            (None, _) => snap.vars = old.and_then(|o| o.vars.clone()),
        }

        if let Some((ups, last_seq, reset)) = p.updates {
            if reset {
                snap.updates.clear();
            }
            if reset || !ups.is_empty() {
                out.push(("updates", String::new(), json!({"device": id, "updates": ups, "last_seq": last_seq, "reset": reset})));
            }
            snap.updates.extend(ups);
            while snap.updates.len() > RECENT_UPDATES {
                snap.updates.pop_front();
            }
            snap.last_seq = last_seq;
        }
        next.reactors.insert(id, snap);
    }
    for id in prev.reactors.keys() {
        if !next.reactors.contains_key(id) {
            out.push(("gone", String::new(), json!({"device": id})));
        }
    }
    let t_exp: BTreeMap<&String, f64> =
        next.reactors.iter().filter_map(|(id, r)| Some((id, r.status.as_ref()?.t_exp?))).collect();
    let now = next.health.as_ref().map(|h| h.time.now);
    out.push(("clock", String::new(), json!({"now": now, "t_exp": t_exp})));
    (next, out)
}

fn same_meta(a: &[VarEntry], b: &[VarEntry]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.meta == y.meta)
}

/// The current state without streaming: the poller's if it runs, else one
/// fresh poll.
pub async fn current(state: &AppState) -> Snapshot {
    if let Some(s) = state.hub.st.lock().unwrap().snapshot.clone() {
        return s;
    }
    poll(&state.backend, &Snapshot::default()).await.0
}

fn data(tick: u64, mut v: Json_) -> String {
    if let Json_::Object(m) = &mut v {
        m.insert("tick".into(), json!(tick));
    }
    v.to_string()
}

async fn run_poller(state: Arc<AppState>) {
    let hub = &state.hub;
    let mut prev = Snapshot::default();
    let mut timer = tokio::time::interval(hub.interval);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        {
            // Checked under the lock subscribers take: none can slip in between.
            let mut st = hub.st.lock().unwrap();
            if hub.tx.receiver_count() == 0 {
                st.snapshot = None;
                st.last_sent.clear();
                st.running = false;
                return;
            }
        }
        let (next, msgs) = poll(&state.backend, &prev).await;
        let tick = next.tick;
        let now = Instant::now();
        {
            let mut st = hub.st.lock().unwrap();
            let first = st.snapshot.is_none();
            st.snapshot = Some(next.clone());
            if first {
                // Clients that connected before the first tick start here.
                let _ = hub.tx.send(Msg { event: "snapshot", tick, data: Arc::new(data(tick, json!(next))) });
                st.last_sent = msgs
                    .iter()
                    .filter(|(_, key, _)| !key.is_empty())
                    .map(|(ev, key, v)| (key.clone(), (stable(v.clone(), volatile(ev)), now)))
                    .collect();
            } else {
                for (ev, key, v) in msgs {
                    if !key.is_empty() {
                        let s = stable(v.clone(), volatile(ev));
                        let fresh = st.last_sent.get(&key).is_some_and(|(o, at)| *o == s && now - *at < REFRESH);
                        if fresh {
                            continue;
                        }
                        st.last_sent.insert(key, (s, now));
                    }
                    let _ = hub.tx.send(Msg { event: ev, tick, data: Arc::new(data(tick, v)) });
                }
                st.last_sent.retain(|k, _| k == "system" || next.reactors.contains_key(k.trim_start_matches("reactor:")));
            }
        }
        prev = next;
    }
}

fn volatile(ev: &str) -> &'static [&'static str] {
    match ev {
        "system" => SYSTEM_VOLATILE,
        "reactor" => REACTOR_VOLATILE,
        _ => &[],
    }
}

// --- the endpoints ---------------------------------------------------------

/// `GET /api/v2/state`.
pub async fn get_state(State(s): State<Arc<AppState>>) -> ApiResult<Json<Snapshot>> {
    Ok(Json(current(&s).await))
}

/// `GET /api/v2/stream`.
pub async fn get_stream(State(s): State<Arc<AppState>>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = mpsc::channel::<Event>(64);
    // Subscribe and take the snapshot under the lock the poller sends under.
    let (mut sub, snap) = {
        let mut st = s.hub.st.lock().unwrap();
        let sub = s.hub.tx.subscribe();
        if !st.running {
            st.running = true;
            tokio::spawn(run_poller(s.clone()));
        }
        (sub, st.snapshot.clone())
    };
    // This connection's manual-control session (B8): told to the page first,
    // renewed while the connection is open.
    let session = s.sessions.open();
    let _ = tx.try_send(Event::default().event("session").data(json!({"session": session}).to_string()));
    tokio::spawn(keep_session_alive(s.clone(), session, tx.clone()));
    let state = s.clone();
    tokio::spawn(async move {
        let mut seen = 0u64;
        if let Some(snap) = snap {
            seen = snap.tick;
            if tx.send(Event::default().event("snapshot").data(json!(snap).to_string())).await.is_err() {
                return;
            }
        }
        loop {
            match sub.recv().await {
                Ok(m) => {
                    // Before the first snapshot only a snapshot is useful.
                    if (seen == 0 && m.event != "snapshot") || (m.tick <= seen && m.event != "snapshot") {
                        continue;
                    }
                    if m.event == "snapshot" {
                        if m.tick <= seen {
                            continue;
                        }
                        seen = m.tick;
                    }
                    if tx.send(Event::default().event(m.event).data(m.data.as_str())).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let snap = state.hub.st.lock().unwrap().snapshot.clone();
                    if let Some(snap) = snap {
                        seen = snap.tick;
                        if tx.send(Event::default().event("snapshot").data(json!(snap).to_string())).await.is_err() {
                            return;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    let stream = futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (Ok(e), rx)) });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// Renews `session` on every reactor it was used on, every
/// [`crate::manual::KEEPALIVE_INTERVAL`], and tells the page what it holds
/// (`manual` events: `{"device", "held": [namespace]}` or `{"device", "error"}`).
/// Stops when the connection is gone; the reactors then release the
/// session's outputs after their TTL.
async fn keep_session_alive(s: Arc<AppState>, session: chibio_api::ids::ManualSession, tx: mpsc::Sender<Event>) {
    let mut tick = tokio::time::interval(crate::manual::KEEPALIVE_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if tx.is_closed() {
            break;
        }
        let Some(devices) = s.sessions.devices(&session) else { break };
        for d in devices {
            let held = match s.backend.reactor_urgent(&d).await {
                Ok(r) => r.manual_keepalive(session.clone()).await,
                Err(e) => Err(e),
            };
            let data = match held {
                Ok(held) => json!({"device": d, "held": held}),
                Err(e) => json!({"device": d, "error": e.to_string()}),
            };
            if tx.send(Event::default().event("manual").data(data.to_string())).await.is_err() {
                break;
            }
        }
    }
    s.sessions.close(&session);
}
