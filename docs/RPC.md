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
| reactor process | HAL (`Reactor` for its own device only; `Controller::health` for the safety config) |
| supervisor | HAL (`Controller`, `HalAdmin`), reactors (`ping`, `status`, `join_experiment`, `leave_experiment`) |
| chibioctl | HAL (everything, for diagnostics) |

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
  per channel. Handlers that block (all HAL operations, all `ReactorControl`
  methods except trivial reads) run through `tokio::task::spawn_blocking` or
  hand the work to the owning thread over a channel and await the reply. A
  handler must never block a runtime worker.
* **Client side:** one connection per (process, server), shared by all
  threads.

## 3. Deadlines

Every call carries a tarpc `context` deadline = now + the method's default
(`chibio_rpc::deadlines`); callers may pass a different one. The server
abandons work whose deadline has passed only where that is safe (it is not
for HAL actuator operations — they complete; the client just gets `Timeout`).

| Group | Default | Methods |
|---|---|---|
| `FAST` | 2 s | HAL `devices`, `health`, `info`; reactor `ping`, `status`, `variables`, `set_variable`, `release_manual`, `script_state`, `history`, `records`; supervisor `list_reactors`, `health`, `time_status`, `current_experiment`, `list_experiments` |
| `ACTUATE` | 3 s | `acquire`, `renew`, `release`, `set_outputs`, `run_pump`, `stop_pumps`, `force_release`, `all_off`, `all_off_everywhere` |
| `TEMPERATURES` | 3 s | `read_temperatures` |
| `SPECTRUM` | 10 s | `measure_spectrum` |
| `MEASURE` | 30 s | reactor `measure`, `calibrate_od` |
| `SCAN` | 35 s | `scan`, `reset_fault`, supervisor `rescan` |
| `LIFECYCLE` | 15 s | `configure`, `start`, `confirm_time`, `create_experiment`, `set_reactor_name`, `restart_reactor`, `reset_heater_lock` |
| `STOP` | 60 s | `stop`, `join_experiment`, `leave_experiment` |
| `LONG` | 120 s | `end_experiment`, `export_csv` |

## 4. Errors

Every service method returns `Result<T, E>` with the domain error
(`HalError` or `ControlError`) serialised as `{"kind": "...", ...}`. The
client facade maps transport-level failures into the same enum:

| tarpc / transport condition | `HalError` | `ControlError` |
|---|---|---|
| `RpcError::DeadlineExceeded` | `Timeout {message}` | `Timeout {message}` |
| connect failed (no socket, `ECONNREFUSED`, …) | `Unavailable {message}` | `Unavailable {message}` |
| `RpcError::Shutdown`, `Send`, `Receive`, codec/IO error mid-call | `Unavailable {message}` | `Unavailable {message}` |
| server-side panic in a handler (caught, request dropped) | `Internal {message}` | `Internal {message}` |

`Timeout` and `Unavailable` mean **the outcome is unknown** — the operation
may or may not have happened. Callers re-read state (`info`, `status`) rather
than retrying blindly. A `ControlError::Hal {error}` carries a HAL error
through a reactor process or the supervisor unchanged.

## 5. Reconnect and retries

* The client connects **lazily** on the first call and after any transport
  failure (the connection is dropped and re-established on the next call).
  Connect timeout: 1 s (counts against the call's deadline).
* **No automatic retries of calls** (operations are not idempotent in
  general). The only retry is the reconnect at the start of a call.
* Reactor processes treat HAL `Unavailable` as "HAL down": they pause
  (`RunState::Paused`), keep polling `info` every 2 s, and on success compare
  `boot_epoch`, re-acquire leases (old ones are `LeaseExpired`) and re-apply
  outputs (§5.2.5).

## 6. Blocking facades

`chibio-rpc` provides `HalClient` (implements `Controller` + `HalAdmin`, and
`Reactor` via `reactor(id)`), `ReactorClient` (`ReactorControl`) and
`SupervisorClient` (`ControlService`). They own a handle to the process's RPC
runtime and `block_on` the async call, so they can be used from plain
threads. Calling them from inside a tokio worker is a bug (they panic in
debug builds); async code uses the generated async clients
(`HalServiceClient`, …) directly.

## 7. Versioning

* All binaries are built from one commit and deployed together; there is no
  wire version negotiation.
* `HalHealth::version`, `PingInfo::version` and `SystemHealth::version` carry
  `CARGO_PKG_VERSION`; the supervisor logs a mismatch with its children.
* Compatible changes: adding a field with `#[serde(default)]`, adding an
  enum variant that older peers never receive. Anything else changes the
  contract and needs the user's sign-off (CLAUDE.md).

## 8. Events

None in v1. Clients poll (`status`, `info`, `health`, `records` with
`after_seq`). The web UI polls every 2 s like the legacy UI.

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
