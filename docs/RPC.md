# Chi.Bio OS — RPC specification (WP 1.2)

How the processes talk to each other. The contract is the set of sync traits
in `chibio-api` (`Controller`, `Reactor`, `HalAdmin`, `ReactorControl`,
`ControlService`); `chibio-rpc` carries them over tarpc. Plan: REFACTORING.md
§4, §5.1 (D3).

## 1. Services and sockets

| Service (`chibio_rpc`) | Server | Socket | Implements on the client side |
|---|---|---|---|
| `HalService` | `chibio-hal` | `<dir>/hal.sock` | `Controller`, `Reactor` (one handle per `DeviceId`), `HalAdmin` |
| `ReactorService` | `chibio-reactor --device <id>` | `<dir>/reactor-<device-id>.sock` | `ReactorControl` |
| `SupervisorService` | `chibio-supervisor` | `<dir>/control.sock` | `ControlService` |

* Socket directory `<dir>`: `$CHIBIO_SOCKET_DIR` if set; otherwise
  `/tmp/chibio` (development, D7) — `/run/chibio` in production (systemd
  `RuntimeDirectory=chibio`, needs permission). Every binary also accepts
  `--socket-dir`. The supervisor passes its directory to its children.
* Servers create `<dir>` (mode 0700) if missing. Before binding, a server
  tries to connect to an existing socket file: if that succeeds, another
  instance is running → exit with an error; otherwise the stale file is
  removed.
* Who calls whom:

| Caller | Callee |
|---|---|
| web, chibioctl | supervisor (`ControlService`), reactors (`ReactorControl`) |
| reactor process | HAL (`Reactor` for its own device only; `Controller::health` for the safety config); supervisor (`time_status`, polled every 2 s for the clock trust state, §5.5; falls back to `/run/systemd/timesync/synchronized` when the supervisor is unreachable) |
| supervisor | HAL (`Controller`, `HalAdmin`), reactors (`ping`, `status`, `join_experiment`, `leave_experiment`) |
| chibioctl | HAL (everything, for diagnostics) |

`HalAdmin::sim_set_od(device, od)` (HAL RPC `sim_set_od`, `DEFAULT`
deadline; `chibioctl sim inoculate <device> <od>`) sets the true OD (0 to 10)
of a **simulated** vial, to inoculate it after the OD calibration on a blank
vial. Only the simulator backend implements it; against the real backend it
fails with `InvalidArgument` and changes nothing; `Absent` if the device is
not in a slot.

## 2. Transport

* `tarpc` **0.38.0** (pinned with `=`), `tarpc::serde_transport::unix` with
  the **JSON** codec (`tokio_serde::formats::Json`); length-delimited frames as
  tarpc does them. Captured traffic stays readable.
* Messages are the serde forms of the `chibio-api` types. Inside DTOs,
  durations are seconds as JSON floats (`serde_util::secs`); `Duration`
  *arguments* of service methods use serde's default `{"secs": …, "nanos": …}`.
* One tokio runtime per process for RPC (multi-thread, 2 worker threads is
  plenty). HAL executors, script threads and the supervisor's child
  management stay plain threads.
* **Server side:** each connection is a `BaseChannel` with default config;
  requests are executed concurrently (`spawn` per request), max 32 in flight
  per channel (tarpc's `max_concurrent_requests`: the 33rd concurrent request
  is *rejected*, not queued; the client reports it as `Unavailable` "server
  busy", and the request was not executed). Handlers that block (all HAL operations, all `ReactorControl`
  methods except trivial reads) run through `tokio::task::spawn_blocking` or
  hand the work to the owning thread over a channel and await the reply. A
  handler must never block a runtime worker.
* **Client side:** one connection per (process, server), shared by all
  threads.

## 3. Deadlines

Every call carries a tarpc `context` deadline = now + the method's default
(`chibio_rpc::deadlines`); callers may pass a different one. The server
abandons work whose deadline has passed only where that is safe: reads, and
HAL operations a client would repeat after a `Timeout` (`acquire`, `renew`,
`set_outputs`, `run_pump`, `pulse`, `scan`, `reset_*`, `reprobe_slot`) are not started
once their deadline has passed (the HAL core also drops them from its
executor queue), so a request that timed out cannot act later. Safety
operations (`all_off`, `all_off_everywhere`, `stop_pumps`, `release`,
`force_release`) are never abandoned and run on their own threads; once an
operation has started it completes, and the client just gets `Timeout`.

| Group | Default | Methods |
|---|---|---|
| `DEFAULT` | 30 s | every method not listed below |
| `MEASURE` | 60 s | reactor `measure` |
| `SCAN` | 60 s | `scan`, `reset_fault`, `reprobe_slot`, supervisor `rescan` |
| `STOP` | 120 s | `deactivate_script`, `deactivate_all`, `join_experiment`, `leave_experiment` |
| `LONG` | 120 s | `end_experiment`, `export_csv` |
| long poll | `max_wait` + 10 s | `wait_events` (§3a) |
| `LIVENESS` | 10 s | the supervisor's polls of its children (HAL `health`, reactor `status`); a child is killed after `max_poll_failures` (6) failed polls in a row |

The reactor's lifecycle calls (docs/UI-BACKEND.md B1): `join(config)` and
`activate_script(name)` use `DEFAULT`; `deactivate_script(name)` and
`deactivate_all()` use `STOP` and are never dropped for a passed deadline
(they switch something off). The "urgent lane" for deactivation is a
`chibio-web` matter.

### 3a. Timed actions and `wait_events`

`Reactor::run_pump(lease, pump, direction, duration, tag)` takes an optional
`tag` (`u64`, chosen by the client, echoed in the completion). New
`Reactor::pulse(lease, output, level, duration, tag)` switches an LED / UV /
laser output on and off again after `duration`, on the HAL's timer
(SAFETY.md §2). Both are service methods of `HalService` with the device as
first argument, deadline group `DEFAULT`; a request that already timed out
is not started (they switch something on). Stops (`run_pump(.., 0, ..)`)
stay safety operations.

`Reactor::wait_events(after_seq, max_wait) -> ActionEvents { instance_id,
events: [ActionCompletion], truncated }` is a **long poll** (EVENTS.md
§5.2): the HAL replies as soon as the device has completions with `seq >
after_seq`, or after `max_wait` with an empty list; `max_wait` is at most
30 s (else `InvalidArgument`) and `0` is a plain read. Notes:

* The call's deadline is `max_wait` plus a margin (`deadlines::
  EVENT_WAIT_MARGIN`, 10 s), not a fixed group: the client computes it. A
  `with_deadline(d)` / `method_deadlines["wait_events"]` override replaces
  the margin, not `max_wait`, so the poll cannot be timed out by its own wait.
* It occupies one in-flight slot of the connection (limit 32) and one
  blocking-pool thread on the server for its duration: one poller per reactor
  process is the intended use. It is a read (`Run::Read`): never started once
  its deadline has passed, never needs a lease.
* `ActionCompletion { seq, tag, action, requested, ran, age, reason }`:
  `action` is `{"kind": "pump", "pump", "direction"}` or `{"kind": "pulse",
  "output", "level"}`; `reason` is one of `completed`, `replaced`, `stopped`,
  `lease_lost`, `fault`; `requested`, `ran` and `age` are seconds (floats).
  `age` is computed when the reply is built, so a reconnecting client gets
  correct ages for events that waited in the buffer.
* `seq` counts per device from 1. The buffer holds the last 1024 completions
  per device; `truncated` is set if events after `after_seq` were already
  dropped. `instance_id` is random per HAL process: a change means the HAL
  restarted (its seqs start over, everything was switched off).
* A poller that gets `Unavailable` / `Timeout` just polls again with the same
  `after_seq`; nothing is lost as long as the HAL keeps running.
* `u64` values (`tag`, `instance_id`) are plain JSON integers: the Rust
  peers keep full precision; a JavaScript peer would not above 2^53.

**Deadlines are not a safety mechanism.** The HAL keeps outputs safe by
itself (leases, heater/UV TTL, pump cap, interlock; docs/SAFETY.md),
whatever a caller does. A deadline only frees the caller from a component
that hangs, so it is chosen never to fire on one that is merely slow
(queueing behind other operations, CPU load on the single core, a slow
eMMC flush). Until 2026-12 the groups were tight (2–3 s for most calls,
chosen for UI responsiveness); a deadline that fired on a slow but working
component caused repeated pump doses, script failure strikes and paused runs
(docs/TIMING-REVIEW.md §2.2, K3). A UI that wants to stay responsive shows
the call as pending instead of shortening its deadline.

**Nested calls** use a shorter inner deadline than the outer call's, so the
outer call reports the inner failure instead of timing out itself (supervisor
`health` → HAL `health` 5 s; `create_experiment` → reactor `join_experiment`
10 s, finished by the reconciliation poll if slower).

## 4. Errors

Every service method returns `Result<T, E>` with the domain error
(`HalError` or `ControlError`) serialised as `{"kind": "...", ...}`. The
client facade maps transport-level failures into the same enum:

| tarpc / transport condition | `HalError` | `ControlError` |
|---|---|---|
| `RpcError::DeadlineExceeded` | `Timeout {message}` | `Timeout {message}` |
| connect failed (no socket, `ECONNREFUSED`, …) | `Unavailable {message}` | `Unavailable {message}` |
| `RpcError::Shutdown`, `Send`, `Channel`, codec/IO error mid-call | `Unavailable {message}` | `Unavailable {message}` |
| server throttled the request (above 32 in flight on the connection; not executed) | `Unavailable {message}` ("server busy") | `Unavailable {message}` |
| server rejected the request (`RpcError::Server` other than throttling) | `Internal {message}` | `Internal {message}` |
| server-side panic in a handler (caught, request dropped) | `Internal {message}` | `Internal {message}` |

`Timeout` and `Unavailable` mean **the outcome is unknown** — the operation
may or may not have happened. Callers re-read state (`info`, `status`) rather
than retrying blindly. A `ControlError::Hal {error}` carries a HAL error
through a reactor process or the supervisor unchanged.

## 5. Reconnect and retries

* The client connects **lazily** on the first call and after any transport
  failure (the connection is dropped and re-established on the next call).
  A connection whose dispatch task has ended (the peer closed it, e.g. the
  server restarted while the client was idle) is detected before the next call
  and replaced, so that call does not fail. Connect timeout: 1 s (counts
  against the call's deadline).
* **No automatic retries of calls** (operations are not idempotent in
  general). The only retry is the reconnect at the start of a call.
* Reactor processes treat HAL `Unavailable` as "HAL down": they pause
  (`RunState::Paused`), keep polling `info` every 2 s, and on success compare
  `boot_epoch`, re-acquire leases (old ones are `LeaseExpired`) and re-apply
  outputs (§5.2.5).

## 6. Blocking facades

`chibio-rpc` provides `HalClient` (implements `Controller` + `HalAdmin`, and
`Reactor` via `reactor(id)` / `device(id)` = `HalClientReactor`),
`ReactorClient` (`ReactorControl`) and `SupervisorClient` (`ControlService`).
They hold a handle to the process's RPC runtime (`RpcRuntime`, or the lazily
created `runtime::global_handle()`), spawn the async call on it and wait on
the calling thread, so they can be used from plain threads. They are also
safe inside a tokio runtime context (e.g. an RPC handler on the blocking
pool calling another service): there the call runs on a separate helper
runtime, and on a multi-thread runtime the wait uses `block_in_place`, so it
never waits for the thread it blocks (WP 4.2). Async code still uses `AsyncHalClient`, `AsyncReactorClient`, `AsyncSupervisorClient` — the
same reconnecting, deadline-aware clients with one `async fn` per service
method — instead of the raw generated `*ServiceClient`s.

Deadline overrides: `client.with_deadline(d)` (every method) or
`client.with_options(ClientOptions { method_deadlines, .. })` (per method name);
both return a handle sharing the connection. Servers: `sock::bind(path)` then
`server::serve_hal` / `serve_reactor` / `serve_supervisor(&runtime_handle,
listener, Arc<dyn …>)`; `ServerHandle::shutdown()` closes all connections at
once and removes the socket file.

## 7. Versioning

* All binaries are built from one commit and deployed together; there is no
  wire version negotiation.
* `HalHealth::version`, `PingInfo::version` and `SystemHealth::version` carry
  `CARGO_PKG_VERSION`; the supervisor logs a mismatch with its children.
* Compatible changes: adding a field with `#[serde(default)]`, adding an
  enum variant that older peers never receive. Anything else changes the
  contract and needs the user's sign-off (CLAUDE.md).

## 8. Events

No server push. Clients poll (`status`, `info`, `health`, `records` with
`after_seq`); the web UI polls every 2 s like the legacy UI. The one
exception is the HAL's long poll `Reactor::wait_events` (§3a), which carries
the completions of timed actions to the reactor process.

### 8a. Additions for the new UI (docs/UI-BACKEND.md)

* `ControlService::set_experiment_notes(experiment: Option<String>, notes:
  String) -> ExperimentInfo` (deadline `DEFAULT`): replaces the free-text
  notes of the current experiment (`None`; `NoExperiment` if there is none)
  or of the experiment in the given folder (`NotFound` if unknown), also
  after it ended. At most 64 KiB (`InvalidArgument` beyond); empty text
  clears. The notes are `ExperimentFile.notes` (flattened into
  `ExperimentInfo`; empty if there are none).
* `ReactorControl::records(RecordQuery)` has a filter and a backward
  direction (B6). `RecordQuery { after_seq, limit, before_seq: Option<u64>,
  filter: RecordFilter { kinds, events, sources } }`; both fields default
  to "forward, unfiltered".
  * `before_seq = None`: records with `seq > after_seq`, oldest first.
    `before_seq = Some(n)`: records with `seq < n`, **newest first**;
    `Some(0)` starts at the newest ("the newest N events"); page on with the
    `seq` of the last (oldest) record of the page; an empty page = nothing
    older. Combined with `after_seq != 0`: `InvalidArgument`.
  * The three lists restrict the result when not empty: a record must match
    every non-empty list (and be in one entry of it). `kinds` are `sample`,
    `event`, `clock_confirmed`, `clock_unresolved` (others:
    `InvalidArgument`); `events` are event names (only event records have
    one); `sources` the record's `source`. `limit` stays 1–1000 and counts
    matching records; a filtered page is short only at the end of the stream.
  * Served from the in-memory tail where it reaches, else from the database
    through a read-only connection (SQL `WHERE`, `LIMIT`). The `events`
    filter uses the `records_event (dev, event)` index; a `kinds` or
    `sources` filter walks the primary key backwards or forwards until it has
    `limit` matches, so a rare match in a long run is a long scan. A client
    that wants that without the reactor process (the web service) reads the
    database itself with the shared read crate (docs/UI-BACKEND.md B4).
* `ExperimentInfo.db_path` (default `""`): the absolute path of the experiment
  database (informational; `chibio-web` no longer reads it for history: B9
  below replaced B4's direct read).

### 8d. Variable history and live updates (docs/UI-BACKEND.md B9)

The web service needs no knowledge of the database or of what is committed.

* `ReactorControl::history(HistoryQuery) -> HistoryRange` (`ReactorService.history`,
  `Run::Read`, deadline `DEFAULT`; **replaces** the old `history(since_t_exp,
  names) -> History` with its 200 points):
  * `HistoryQuery {names: [string] (<= 64), from_t_exp: f64|null (default 0),
    to_t_exp: f64|null (default: the newest sample, committed or not),
    max_points: u32 (1..=10000, default 500)}`. Times are corrected experiment
    seconds. Bad range or sizes: `InvalidArgument`; no experiment:
    `NoExperiment`.
  * `HistoryRange {from_t_exp, to_t_exp, bucket_s, series: [{name, points:
    [{t_exp, min, max, mean, n, tentative, unresolved}]}], last_seq}`: the
    range cut into `max_points` equal buckets, one point per non-empty bucket
    (min/max/mean, mean time, sample count); series in the order of `names`;
    numeric values only (bool as 0/1); unknown names give empty series.
    `last_seq` is the highest record `seq` included.
  * The reactor merges the database (read-only connection, bounded chunks,
    statement time limits: STATE.md §14) with its in-memory tail of records
    above the database's highest `seq`: committed and uncommitted values both
    appear, once each, whatever the flush timing. Clock corrections still in
    memory apply to committed samples too.
* `ControlService::experiment_history(experiment: Option<String>, device,
  HistoryQuery) -> HistoryRange` (`SupervisorService.experiment_history`, deadline
  `DEFAULT`): the call the web service uses. `experiment = None` is the
  current one. If it is the current experiment and the device's reactor
  process is up, the supervisor forwards to the reactor's `history`; otherwise
  (ended experiment, reactor restarting, not yet joined) it answers from the
  experiment database alone, with the same shape (`last_seq` = the database's
  highest). Unknown folder: `NotFound`; none given and none current:
  `NoExperiment`.
* `ReactorControl::variable_updates(after_seq: u64, names: [string], limit: u32)
  -> VariableUpdates` (`Run::Read`): the values of `sample` records with `seq >
  after_seq` from the in-memory tail, as `{updates: [{seq, t_exp, t_tentative,
  name, value}], last_seq, truncated}`. `names` empty = all; `limit` (1..=1000)
  counts records examined. Poll again with `after_seq = last_seq`; the first
  call after a `history` uses its `last_seq`, which joins the two exactly.
  `truncated` means records after `after_seq` already left the tail (reload the
  history). The reactor has no push channel: `chibio-web` polls this and
  publishes each batch as a stream event (`{t_exp, name, value}` per update),
  so UI clients never subscribe to raw `sample` records.
* `chibio_store_read::history_range` remains as the implementation
  (`chibio_control::storage::history`); nothing else calls it.

### 8b. Manual control (docs/UI-BACKEND.md B8)

`ManualSession` is a JSON string (1-64 of `[0-9A-Za-z_-]`), chosen by the
client. `ReactorService` methods (all deadline `DEFAULT`):

* `manual_set(session, name: VarName, value: Value) -> Value`: manual control
  of a raw variable (`heater.duty`, `pump1.rate`, `pump1.period`, ...).
  Creates the session if needed, renews it, and takes the resource namespace
  if nobody owns it (`led_v` takes `led_b` and `led_i`). A resource owned by a
  script or another session: `ResourceBusy {resource, owner}` with owner
  `script:<name>` / `manual:<session>`. A variable that is not raw:
  `InvalidArgument` (use `set_variable`). Type and range checks as before.
  Not started once its deadline has passed (it switches something on).
* `release_manual(session, resource: String) -> ()`: gives a namespace back
  (outputs go safe); no-op if the session does not hold it. A safety
  operation: never dropped for a passed deadline.
* `manual_keepalive(session) -> [String]`: renews the session and returns the
  namespaces it holds now (`[]` for an unknown or expired session; nothing is
  created). Never dropped for a passed deadline.
* `set_variable` on a raw variable is rejected: `ReadOnly {name, reason}`
  with a reason that points to `manual_set`.

A session not renewed for `manual_session_ttl` (10 s) is released by the
reactor (record `manual_released`, STATE.md §6.2) and its outputs go safe; it
is not checkpointed, a reactor restart ends it. `Owner` serialises as
`"runtime" | "none" | "manual:<session>" | "script:<name>"`.
`chibio-web` calls `manual_keepalive` about every 3 s for each open stream
connection and `manual_set` / `release_manual` from its manual-control routes.

### 8c. Script library and validation (docs/UI-BACKEND.md B3, B5)

Two reads on the reactor service (deadline `DEFAULT`; served from the
reactor's script directory, no hardware, any state):

* `ReactorControl::library() -> [LibraryScript]`. Standard scripts first,
  then by path.
  ```json
  {"name": "cycle", "path": "std/cycle.rhai", "title": "Cycle",
   "description": "...", "standard": true,
   "needs": ["od_calibration"], "owns": ["stir", "pump1", "pump2"],
   "options": [VarMeta, ...], "exports": [VarMeta, ...],
   "error": null}
  ```
  `error` is a string if the file does not load (then `needs`, `owns`,
  `options` and `exports` are empty and `title` is the name). `VarMeta`
  entries have `owner: "script:<name>"` and are declared, not live: values
  come from `variables` once the reactor has joined.
* `ReactorControl::validate_config(RunConfig) -> ConfigCheck`:
  `{"errors": [{"script": "cycle" | null, "message": "..."}], "warnings": [...]}`.
  Messages are ready to display. An RPC error means the call itself failed
  (`Unavailable`, ...), never that the configuration is bad. `join` runs the
  same checks and fails with `Script {script, message}` (a script that does
  not load) or `InvalidArgument {message}` (other errors) instead of
  returning them.

`VarMeta` (in `variables`, `library`) gains optional presentation fields:
`label`, `group`, `advanced` (omitted when false), `choices` (omitted when
empty; strings or ints), `step`, `precision`. `choices` are enforced by the
store: a write outside them fails with `InvalidArgument {message: "cycle.mode
must be one of: turbidostat, chemostat, off"}`.

Error messages are written to be shown as they are: `OutOfRange` gained
`unit` (`#[serde(default)]`) and its `Display` reads
`"od_calibration.interval_s must be between 6 and 3600 s"` (or `must be at
least ...` / `must be at most ...`, without the unit if there is none);
`TypeMismatch` reads `"x.y must be a whole number, not text"`.

`MeasureRequest::Od {n}`: `n` may be left out of the JSON and is then
`OD_READINGS` = 4, the number of readings legacy `runExperiment` averages.

## 9. Fallback: hand-rolled JSON RPC

Only if tarpc proves unworkable (it builds and runs on the device: WP 0.1
smoke test, ≈ 0.5 ms per call). Then `chibio-rpc` changes, nothing else:
* frames: 4-byte big-endian length + UTF-8 JSON;
* per service a request enum `#[serde(tag = "method", content = "params")]`
  (variants named like the trait methods, snake_case) and a response enum;
* envelope `{"v": 1, "id": n, "timeout_ms": t, "req": {...}}`; responses
  `{"v": 1, "id": n, "ok": …}` or `{"v": 1, "id": n, "err": {"kind": …, "message": …}}`;
* one thread per connection on the server; the client struct implements the
  same trait, with lazy reconnect and per-call timeouts as above.

## 10. Measured latency (WP 2.1)

`crates/chibio-rpc/tests/latency.rs`: blocking facade, JSON codec, Unix
socket, `spawn_blocking` handler, trivial fake implementation, one caller.
Release build, `cargo test --release --test latency -- --nocapture`
(device: `deploy/device-test.sh -p chibio-rpc --release -- --nocapture`).

| Call (payload) | Host (median / p99) | BeagleBone Black armv7, 1 core (median / p99) |
|---|---|---|
| unit-returning (`release`, `all_off`; `ping` is the same) | 43 / 69 us | 1.6 / 1.9 ms |
| `read_temperatures` | 42 / 62 us | 1.7 / 2.0 ms |
| `info` (one `ReactorInfo`) | 61 / 93 us | 2.3 / 2.5 ms |
| `variables` (4 variables) / `records` (4) | 66 / 93 us | 2.3 / 2.6 ms |
| `health` (`HalHealth`) | 79 / 110 us | 2.7 / 3.5 ms |
| `devices` (8 x `ReactorInfo`) | 126 / 177 us | 3.5 / 4.0 ms |
| `status` (full `ReactorStatus`, 4 scripts) | 139 / 200 us | 3.8 / 4.1 ms |
| throughput, 4 caller threads, one connection | about 56 000 calls/s | about 790 calls/s |

On the device a trivial call costs about 1.6 ms, of which most is CPU time on
the single 1 GHz core (client thread, two runtime threads, blocking pool
thread, JSON encode/decode); that is about 3x the 0.5 ms of the WP 0.1 smoke
test, which used the raw generated client in one async task. It is far below
the cycle times that matter (2 s samples, 1 s measurements): a reactor's
per-second traffic is a handful of calls.
