//! `/api/v2`: the JSON interface of the web service (REFACTORING.md §5.6;
//! docs/UI-REDESIGN.md §5), a thin layer
//! over `ControlService` (supervisor) and `ReactorControl` (reactor
//! processes).
//!
//! | Method and path | Calls |
//! |---|---|
//! | `GET  /health` | supervisor `health` |
//! | `POST /rescan` | supervisor `rescan` |
//! | `GET  /reactors` | `list_reactors` + every reactor's `status` |
//! | `GET  /stream` | live stream, SSE ([`crate::stream`]) |
//! | `GET  /state` | the stream's snapshot without streaming |
//! | `GET  /reactors/{id}` | aggregate: entry, `status`, `variables`, the latest records, `history` (one request for a reactor page) |
//! | `GET  /reactors/{id}/variables` | `variables` (metadata, owners, values) |
//! | `PUT  /reactors/{id}/variables/{name}` `{"value": v}` | `set_variable` |
//! | `PUT  /reactors/{id}/manual/{name}` `{"session", "value"}` | `manual_set` (raw variables; the session of an open stream connection) |
//! | `POST /reactors/{id}/release/{resource}` `{"session"}` | `release_manual` |
//! | `GET  /reactors/{id}/library` | `library` (the reactor's script library with declarations) |
//! | `POST /reactors/{id}/validate` (`RunConfig`; empty body: the standard set) | `validate_config` |
//! | `GET  /reactors/{id}/scripts` | `status().scripts` |
//! | `GET  /reactors/{id}/scripts/{name}/state` | `script_state` |
//! | `POST /reactors/{id}/join` (`RunConfig`; empty body: the standard set) | `join`: add the reactor to the current experiment, all scripts inactive |
//! | `POST /reactors/{id}/scripts/{name}/activate`, `/deactivate` | `activate_script`, `deactivate_script` |
//! | `POST /reactors/{id}/all_off` | `deactivate_all` (urgent lane) |
//! | `PUT  /reactors/{id}/name` `{"name": s or null}` | supervisor `set_reactor_name` |
//! | `GET  /reactors/{id}/history?since_t_exp=&names=a,b` | `history` |
//! | `GET  /reactors/{id}/records?after_seq=&limit=&before_seq=&kinds=&events=&sources=` | `records` (without `after_seq` / `before_seq`: the latest `limit`; `before_seq=0`: newest first, page backwards) |
//! | `POST /reactors/{id}/measure` (`MeasureRequest`) | `measure` |
//! | `POST /reactors/{id}/restart`, `/reset_fault`, `/reset_heater_lock` | supervisor |
//! | `GET  /time`, `POST /time/confirm` `{"now": epoch_ms}` | `time_status`, `confirm_time` |
//! | `GET  /experiments`, `GET /experiments/current` | `list_experiments`, `current_experiment` |
//! | `POST /experiments` (`CreateExperiment`) | `create_experiment` |
//! | `POST /experiments/current/end` | `end_experiment` |
//! | `POST /experiments/export` (`ExportRequest`) | `export_csv` |
//! | `PUT  /experiments/{folder}/notes` `{"notes": s}` | `set_experiment_notes` (also after the end; ≤ 64 KiB) |
//! | `GET  /experiments/{folder}/history?device=&names=a,b&from=&to=&points=` | long-range history, read here from the experiment database (read-only; UI-BACKEND.md B4) |
//! | `GET  /experiments/{folder}/export.csv?device=&include_unresolved=` | `export_csv`, then streams the file |
//! | `GET  /experiments/{folder}/export/{file}?include_unresolved=` | `export_csv`, then streams that file (only paths the supervisor names) |
//!
//! `{folder}` may be `current`. Errors: see [`crate::error`].

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use chibio_api::EpochMs;
use chibio_api::control::*;
use chibio_api::ids::{DeviceId, ManualSession};
use chibio_api::time::TimeStatus;
use chibio_api::vars::{VarName, VarSnapshot, Value};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json_, json};
use tower::ServiceExt;

use crate::AppState;
use crate::error::{ApiError, ApiResult};

type S = State<Arc<AppState>>;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/stream", get(crate::stream::get_stream))
        .route("/state", get(crate::stream::get_state))
        .route("/health", get(health))
        .route("/rescan", post(rescan))
        .route("/reactors", get(list_reactors))
        .route("/reactors/{id}", get(get_reactor))
        .route("/reactors/{id}/variables", get(variables))
        .route("/reactors/{id}/variables/{name}", put(set_variable))
        .route("/reactors/{id}/manual/{name}", put(manual_set))
        .route("/reactors/{id}/release/{resource}", post(release_manual))
        .route("/reactors/{id}/library", get(library))
        .route("/reactors/{id}/validate", post(validate))
        .route("/reactors/{id}/scripts", get(scripts))
        .route("/reactors/{id}/scripts/{name}/state", get(script_state))
        .route("/reactors/{id}/join", post(join))
        .route("/reactors/{id}/scripts/{name}/activate", post(activate))
        .route("/reactors/{id}/scripts/{name}/deactivate", post(deactivate))
        .route("/reactors/{id}/all_off", post(all_off))
        .route("/reactors/{id}/name", put(set_name))
        .route("/reactors/{id}/history", get(history))
        .route("/reactors/{id}/records", get(records))
        .route("/reactors/{id}/measure", post(measure))
        .route("/reactors/{id}/restart", post(restart))
        .route("/reactors/{id}/reset_fault", post(reset_fault))
        .route("/reactors/{id}/reset_heater_lock", post(reset_heater_lock))
        .route("/time", get(time_status))
        .route("/time/confirm", post(confirm_time))
        .route("/experiments", get(list_experiments).post(create_experiment))
        .route("/experiments/current", get(current_experiment))
        .route("/experiments/current/end", post(end_experiment))
        .route("/experiments/export", post(export))
        .route("/experiments/{folder}/notes", put(set_notes))
        .route("/experiments/{folder}/history", get(history_range))
        .route("/experiments/{folder}/export.csv", get(export_csv_download))
        .route("/experiments/{folder}/export/{file}", get(export_file))
        .fallback(|| async { ApiError::not_found("no such endpoint") })
}

/// Parses a device ID path segment.
pub fn device_id(s: &str) -> ApiResult<DeviceId> {
    DeviceId::new(s).map_err(|e| ApiError::bad_request(e.to_string()))
}

fn ok() -> Json<Json_> {
    Json(json!({"ok": true}))
}

// --- supervisor -----------------------------------------------------------

async fn health(State(s): S) -> ApiResult<Json<SystemHealth>> {
    let h = s.backend.sup().await?.health().await?;
    s.backend.remember_entries(&h.reactors);
    Ok(Json(h))
}

async fn rescan(State(s): S) -> ApiResult<Json<chibio_api::hal::ScanResult>> {
    let r = s.backend.sup().await?.rescan().await?;
    s.backend.forget_entries();
    Ok(Json(r))
}

#[derive(Serialize)]
struct ReactorView {
    #[serde(flatten)]
    entry: ReactorEntry,
    status: Option<ReactorStatus>,
    status_error: Option<ControlError>,
}

async fn view(s: &AppState, entry: ReactorEntry) -> ReactorView {
    let res = match s.backend.reactor_at(&entry.socket).await {
        Ok(r) => r.status().await,
        Err(e) => Err(e),
    };
    let (status, status_error) = match res {
        Ok(st) => (Some(st), None),
        Err(e) => (None, Some(e)),
    };
    ReactorView { entry, status, status_error }
}

async fn list_reactors(State(s): S) -> ApiResult<Json<Vec<ReactorView>>> {
    let entries = s.backend.sup().await?.list_reactors().await?;
    s.backend.remember_entries(&entries);
    // One call per reactor, each on its own connection.
    let views = join_all(entries.into_iter().map(|e| view(&s, e))).await;
    Ok(Json(views))
}

/// A reactor page in one request. Parts that fail are `null` (with
/// `status_error` saying why); the entry is always there.
#[derive(Serialize)]
struct ReactorAggregate {
    #[serde(flatten)]
    view: ReactorView,
    variables: Option<VarSnapshot>,
    records: Option<RecordPage>,
    history: Option<History>,
}

/// Records in the aggregate.
const AGGREGATE_RECORDS: u32 = 200;

async fn get_reactor(State(s): S, Path(id): Path<String>) -> ApiResult<Json<ReactorAggregate>> {
    let entry = s.backend.entry(&device_id(&id)?).await?;
    let socket = entry.socket.clone();
    let view = view(&s, entry).await;
    if view.status.is_none() {
        return Ok(Json(ReactorAggregate { view, variables: None, records: None, history: None }));
    }
    let r = s.backend.reactor_at(&socket).await?;
    // At most MAX_FAN_OUT (3) calls at once under one guard.
    let records = async {
        let probe = r.records(RecordQuery { after_seq: PROBE_SEQ, limit: 1, ..Default::default() }).await?;
        let after_seq = probe.last_seq.saturating_sub(u64::from(AGGREGATE_RECORDS));
        r.records(RecordQuery { after_seq, limit: AGGREGATE_RECORDS, ..Default::default() }).await
    };
    let (variables, records, history) = futures::join!(
        r.variables(),
        records,
        r.history(HistoryQuery { since_t_exp: None, names: None })
    );
    Ok(Json(ReactorAggregate { view, variables: variables.ok(), records: records.ok(), history: history.ok() }))
}

async fn time_status(State(s): S) -> ApiResult<Json<TimeStatus>> {
    Ok(Json(s.backend.sup().await?.time_status().await?))
}

#[derive(Deserialize)]
struct ConfirmTime {
    /// The user-confirmed time, epoch milliseconds (browser `Date.now()`).
    now: EpochMs,
}

async fn confirm_time(State(s): S, Json(b): Json<ConfirmTime>) -> ApiResult<Json<TimeStatus>> {
    Ok(Json(s.backend.sup().await?.confirm_time(b.now).await?))
}

async fn list_experiments(State(s): S) -> ApiResult<Json<Vec<ExperimentInfo>>> {
    Ok(Json(s.backend.sup().await?.list_experiments().await?))
}

async fn current_experiment(State(s): S) -> ApiResult<Json<Option<ExperimentInfo>>> {
    Ok(Json(s.backend.sup().await?.current_experiment().await?))
}

async fn create_experiment(State(s): S, Json(b): Json<CreateExperiment>) -> ApiResult<(StatusCode, Json<ExperimentInfo>)> {
    let e = s.backend.sup().await?.create_experiment(b).await?;
    Ok((StatusCode::CREATED, Json(e)))
}

async fn end_experiment(State(s): S) -> ApiResult<Json<ExperimentInfo>> {
    Ok(Json(s.backend.sup().await?.end_experiment().await?))
}

async fn export(State(s): S, Json(b): Json<ExportRequest>) -> ApiResult<Json<ExportResult>> {
    Ok(Json(s.backend.sup().await?.export_csv(b).await?))
}

#[derive(Deserialize)]
struct ExportQuery {
    device: Option<String>,
    #[serde(default)]
    include_unresolved: bool,
}

/// The folder of `{folder}` (`current` = the current experiment).
async fn experiment_info(s: &AppState, folder: &str) -> ApiResult<ExperimentInfo> {
    let sup = s.backend.sup().await?;
    if folder == "current" {
        return sup.current_experiment().await?.ok_or(ControlError::NoExperiment.into());
    }
    sup.list_experiments()
        .await?
        .into_iter()
        .find(|e| e.file.folder == folder)
        .ok_or_else(|| ApiError::not_found(format!("experiment {folder}")))
}

/// Streams `path` as a download.
async fn send_file(path: &std::path::Path) -> ApiResult<Response> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "export.csv".into());
    let req = Request::builder().body(Body::empty()).expect("valid request");
    let resp = match tower_http::services::ServeFile::new(path).oneshot(req).await {
        Ok(r) => r,
        Err(e) => match e {},
    };
    if resp.status() == StatusCode::NOT_FOUND {
        return Err(ApiError::not_found(format!("file {name}")));
    }
    let mut resp = resp.into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/csv; charset=utf-8"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{}\"", name.replace('"', ""))) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(resp)
}

async fn export_csv_download(
    State(s): S,
    Path(folder): Path<String>,
    Query(q): Query<ExportQuery>,
) -> ApiResult<Response> {
    let info = experiment_info(&s, &folder).await?;
    let devices = match &q.device {
        Some(d) => Some(vec![device_id(d)?]),
        None => None,
    };
    let req = ExportRequest { experiment: Some(info.file.folder.clone()), devices, include_unresolved: q.include_unresolved };
    let res = s.backend.sup().await?.export_csv(req).await?;
    match res.files.as_slice() {
        [one] => send_file(std::path::Path::new(one)).await,
        [] => Err(ApiError::not_found("the export produced no files")),
        many => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_argument",
            format!("{} files were exported; select one with ?device=<id> or fetch them from export/<file>", many.len()),
        )),
    }
}

/// Serves one file of an export. The file is (re)exported by the supervisor
/// and only a path it names is served: the web service never builds export
/// paths or reads the experiment folders itself.
async fn export_file(
    State(s): S,
    Path((folder, file)): Path<(String, String)>,
    Query(q): Query<ExportQuery>,
) -> ApiResult<Response> {
    // Only plain file names.
    if file.is_empty() || file.contains(['/', '\\']) || file.starts_with('.') || !file.ends_with(".csv") {
        return Err(ApiError::bad_request("bad file name"));
    }
    let info = experiment_info(&s, &folder).await?;
    let req = ExportRequest { experiment: Some(info.file.folder.clone()), devices: None, include_unresolved: q.include_unresolved };
    let res = s.backend.sup().await?.export_csv(req).await?;
    let path = res
        .files
        .iter()
        .find(|f| std::path::Path::new(f.as_str()).file_name().is_some_and(|n| n.to_string_lossy() == file))
        .ok_or_else(|| ApiError::not_found(format!("export file {file}")))?;
    send_file(std::path::Path::new(path)).await
}

#[derive(Deserialize)]
struct SetNotes {
    notes: String,
}

async fn set_notes(State(s): S, Path(folder): Path<String>, Json(b): Json<SetNotes>) -> ApiResult<Json<ExperimentInfo>> {
    let which = (folder != "current").then_some(folder);
    Ok(Json(s.backend.sup().await?.set_experiment_notes(which, b.notes).await?))
}

#[derive(Deserialize)]
struct RangeParams {
    device: String,
    /// Comma-separated variable names (≤ 64).
    names: String,
    /// Experiment time range, seconds.
    from: f64,
    to: f64,
    /// Points per series (1–10000), default 500.
    points: Option<usize>,
}

/// Long-range history, read by the web service directly from the experiment
/// database (read-only, on the blocking pool), never through the reactor
/// process: a long query must not block it (UI-BACKEND.md B4). The database
/// lags the live data by up to a minute; `db_last_seq` says where to join
/// the live stream.
async fn history_range(
    State(s): S,
    Path(folder): Path<String>,
    Query(q): Query<RangeParams>,
) -> ApiResult<Json<chibio_store_read::history::HistoryRange>> {
    let info = experiment_info(&s, &folder).await?;
    let device = device_id(&q.device)?;
    let names = list(&Some(q.names));
    if names.is_empty() {
        return Err(ApiError::bad_request("names: at least one variable"));
    }
    let points = q.points.unwrap_or(500);
    let db = std::path::PathBuf::from(&info.db_path);
    let res = tokio::task::spawn_blocking(move || {
        chibio_store_read::history::history_range(&db, &device, &names, q.from, q.to, points)
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?;
    res.map(Json).map_err(db_error)
}

fn db_error(e: chibio_store_read::DbError) -> ApiError {
    use chibio_store_read::DbError::*;
    match e {
        Invalid(m) => ApiError::bad_request(m),
        NotFound(p) => ApiError::not_found(format!("no database at {}", p.display())),
        Timeout(_) => ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "timeout", "the history query took too long; choose a shorter range or fewer points"),
        e => ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "io", e.to_string()),
    }
}

// --- reactors -------------------------------------------------------------

async fn variables(State(s): S, Path(id): Path<String>) -> ApiResult<Json<VarSnapshot>> {
    let r = s.backend.reactor(&device_id(&id)?).await?;
    Ok(Json(r.variables().await?))
}

#[derive(Deserialize)]
struct SetValue {
    value: Value,
}

async fn set_variable(
    State(s): S,
    Path((id, name)): Path<(String, String)>,
    Json(b): Json<SetValue>,
) -> ApiResult<Json<Json_>> {
    let name = VarName::new(name).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let r = s.backend.reactor(&device_id(&id)?).await?;
    let stored = r.set_variable(name.clone(), b.value).await?;
    Ok(Json(json!({"name": name, "value": stored})))
}

#[derive(Deserialize)]
struct ManualSet {
    session: String,
    value: Value,
}

#[derive(Deserialize)]
struct SessionBody {
    session: String,
}

fn session(s: &str) -> ApiResult<ManualSession> {
    ManualSession::new(s).map_err(|e| ApiError::bad_request(format!("session: {e}")))
}

/// Manual control needs the session of an open stream connection: it is what
/// keeps the session alive, and what releases it when the page goes away.
async fn manual_set(
    State(s): S,
    Path((id, name)): Path<(String, String)>,
    Json(b): Json<ManualSet>,
) -> ApiResult<Json<Json_>> {
    let name = VarName::new(name).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let device = device_id(&id)?;
    let session = session(&b.session)?;
    if !s.sessions.use_on(&session, &device) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_session",
            "manual control needs an open live connection: reload the page",
        ));
    }
    let r = s.backend.reactor(&device).await?;
    let stored = r.manual_set(session, name.clone(), b.value).await?;
    Ok(Json(json!({"name": name, "value": stored})))
}

async fn release_manual(
    State(s): S,
    Path((id, resource)): Path<(String, String)>,
    Json(b): Json<SessionBody>,
) -> ApiResult<Json<Json_>> {
    let session = session(&b.session)?;
    let r = s.backend.reactor_urgent(&device_id(&id)?).await?;
    r.release_manual(session, resource).await?;
    Ok(ok())
}

async fn library(State(s): S, Path(id): Path<String>) -> ApiResult<Json<Vec<LibraryScript>>> {
    let r = s.backend.reactor(&device_id(&id)?).await?;
    Ok(Json(r.library().await?))
}

async fn validate(State(s): S, Path(id): Path<String>, body: axum::body::Bytes) -> ApiResult<Json<ConfigCheck>> {
    let config = run_config(&body)?;
    let r = s.backend.reactor(&device_id(&id)?).await?;
    Ok(Json(r.validate_config(config).await?))
}

async fn scripts(State(s): S, Path(id): Path<String>) -> ApiResult<Json<Vec<ScriptStatus>>> {
    let r = s.backend.reactor(&device_id(&id)?).await?;
    Ok(Json(r.status().await?.scripts))
}

async fn script_state(
    State(s): S,
    Path((id, name)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Map<String, Json_>>> {
    let r = s.backend.reactor(&device_id(&id)?).await?;
    Ok(Json(r.script_state(name).await?))
}

/// A run configuration from a request body; empty: the standard set.
fn run_config(body: &[u8]) -> ApiResult<RunConfig> {
    if body.iter().all(u8::is_ascii_whitespace) {
        Ok(RunConfig::standard())
    } else {
        serde_json::from_slice::<RunConfig>(body).map_err(|e| ApiError::bad_request(format!("run configuration: {e}")))
    }
}

async fn join(State(s): S, Path(id): Path<String>, body: axum::body::Bytes) -> ApiResult<Json<Json_>> {
    let config = run_config(&body)?;
    let r = s.backend.reactor(&device_id(&id)?).await?;
    r.join(config).await?;
    Ok(ok())
}

async fn activate(State(s): S, Path((id, name)): Path<(String, String)>) -> ApiResult<Json<Json_>> {
    let r = s.backend.reactor(&device_id(&id)?).await?;
    r.activate_script(name).await?;
    Ok(ok())
}

async fn deactivate(State(s): S, Path((id, name)): Path<(String, String)>) -> ApiResult<Json<Json_>> {
    // Switching off is a safety action: the urgent lane.
    let r = s.backend.reactor_urgent(&device_id(&id)?).await?;
    r.deactivate_script(name).await?;
    Ok(ok())
}

async fn all_off(State(s): S, Path(id): Path<String>) -> ApiResult<Json<Json_>> {
    let r = s.backend.reactor_urgent(&device_id(&id)?).await?;
    r.deactivate_all().await?;
    Ok(ok())
}

#[derive(Deserialize)]
struct SetName {
    name: Option<String>,
}

async fn set_name(State(s): S, Path(id): Path<String>, Json(b): Json<SetName>) -> ApiResult<Json<Json_>> {
    s.backend.sup().await?.set_reactor_name(device_id(&id)?, b.name).await?;
    s.backend.forget_entries();
    Ok(ok())
}

#[derive(Deserialize)]
struct HistoryParams {
    since_t_exp: Option<f64>,
    /// Comma-separated variable names.
    names: Option<String>,
}

async fn history(State(s): S, Path(id): Path<String>, Query(q): Query<HistoryParams>) -> ApiResult<Json<History>> {
    let r = s.backend.reactor(&device_id(&id)?).await?;
    let names = q.names.map(|n| n.split(',').filter(|x| !x.is_empty()).map(str::to_string).collect());
    Ok(Json(r.history(HistoryQuery { since_t_exp: q.since_t_exp, names }).await?))
}

#[derive(Deserialize)]
struct RecordParams {
    /// Records with `seq >` this. Absent: the most recent `limit` records.
    after_seq: Option<u64>,
    limit: Option<u32>,
    /// Backwards, newest first: records with `seq <` this; `0` = from the
    /// newest. Page on with the oldest `seq` of the previous page.
    before_seq: Option<u64>,
    /// Comma-separated filters (UI-BACKEND.md B6): record kinds, event
    /// names, sources. Each non-empty list must match.
    kinds: Option<String>,
    events: Option<String>,
    sources: Option<String>,
}

fn list(s: &Option<String>) -> Vec<String> {
    s.as_deref().unwrap_or("").split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

/// An `after_seq` that no record can have: asks the reactor for `last_seq`
/// only (served from its in-memory tail; `u64::MAX - 1` because the reactor
/// computes `after_seq + 1`).
const PROBE_SEQ: u64 = u64::MAX - 1;

/// Pages through the data stream. Without `after_seq` it returns the latest
/// `limit` records: the reactor keeps the last 1000 in memory, so this never
/// touches the packet files. An explicit `after_seq` older than that tail makes
/// the reactor read the packets from disk (up to the whole experiment): use
/// `/history` for charts, and page forward from `last_seq` for new records.
async fn records(State(s): S, Path(id): Path<String>, Query(q): Query<RecordParams>) -> ApiResult<Json<RecordPage>> {
    let r = s.backend.reactor(&device_id(&id)?).await?;
    let limit = q.limit.unwrap_or(200).clamp(1, 1000);
    let filter = RecordFilter { kinds: list(&q.kinds), events: list(&q.events), sources: list(&q.sources) };
    if q.before_seq.is_some() || filter != RecordFilter::default() {
        if q.before_seq.is_some() && q.after_seq.is_some_and(|a| a > 0) {
            return Err(ApiError::bad_request("before_seq and after_seq cannot be combined"));
        }
        let query = RecordQuery { after_seq: q.after_seq.unwrap_or(0), limit, before_seq: q.before_seq, filter };
        return Ok(Json(r.records(query).await?));
    }
    let after_seq = match q.after_seq {
        Some(a) => a,
        None => {
            let probe = r.records(RecordQuery { after_seq: PROBE_SEQ, limit: 1, ..Default::default() }).await?;
            probe.last_seq.saturating_sub(u64::from(limit))
        }
    };
    Ok(Json(r.records(RecordQuery { after_seq, limit, ..Default::default() }).await?))
}

async fn measure(State(s): S, Path(id): Path<String>, Json(m): Json<MeasureRequest>) -> ApiResult<Json<MeasureResult>> {
    let r = s.backend.reactor(&device_id(&id)?).await?;
    Ok(Json(r.measure(m).await?))
}

async fn restart(State(s): S, Path(id): Path<String>) -> ApiResult<Json<Json_>> {
    s.backend.sup().await?.restart_reactor(device_id(&id)?).await?;
    s.backend.forget_entries();
    Ok(ok())
}

async fn reset_fault(State(s): S, Path(id): Path<String>) -> ApiResult<Json<Json_>> {
    s.backend.sup().await?.reset_fault(device_id(&id)?).await?;
    Ok(ok())
}

async fn reset_heater_lock(State(s): S, Path(id): Path<String>) -> ApiResult<Json<Json_>> {
    s.backend.sup().await?.reset_heater_lock(device_id(&id)?).await?;
    Ok(ok())
}
