# Todos

Future enhancements (not bugs; suspected bugs go to docs/openissues.md).

## Web UI: event log view
The new web UI has no events tab: the UI holds no business logic and does
not read records or event logs (CLAUDE.md, "Design assumptions"). A log
view of a reactor's non-sample records (events, script logs, warnings) is
wanted later. It needs a backend extension first: an API that serves the
log for display (server-side filters by event name and source, paging, live
tail, and the list of distinct names and sources per experiment), so the UI
only displays what it gets. (User, 2026-12-09.)

## Variable metadata: declaration order
The `variables` snapshot is sorted by name, so the UI takes the field order
from the library listing, which lists options before exports; groups then
come out in the wrong order (e.g. thermostat's "At target" before
"Temperature"). Add an `order` to `VarMeta`, or order groups by first
declaration across options and exports. (Web session, 2026-12-10.)

## Readable owner in `ResourceBusy` for manual sessions
The message reads "pump2 is controlled by manual:web-14eeb8-…". A wording for
people ("another browser page (manual control)") would be better for
display; keep `owner` as it is. (Web session, 2026-12-10.)

## Units for the fluorescence exports
`cycle.fpN_base`, `fpN_emit1` and `fpN_emit2` have no unit; "counts" and
"ratio to base" would help. (Web session, 2026-12-10.)

## Browser connection limit for the live stream
Each browser tab holds one SSE connection, and browsers allow 6 connections
per host over HTTP/1.1: with 6 or more tabs open on the device, further tabs
hang. Options: HTTP/2 (needs TLS in browsers), or one shared stream per
browser across its tabs (BroadcastChannel; note that B8 ties manual
sessions to a stream connection). Needs a decision. (Web session,
2026-12-10.)

## Simulated experiments from the web UI
Users who change a control script should be able to try it on a simulated
experiment in accelerated time and watch it in the web UI, and to act on the
simulated culture while it runs: inoculate, dilute and so on. Today the
simulator is a developer tool: it is chosen when the stack starts, and the
culture is changed only through `chibioctl sim …` (e.g. `sim inoculate`,
backed by `HalAdmin::sim_set_od`). Needs a decision on how a simulated
experiment is started next to (or instead of) the real hardware, how the UI
shows that it is simulated, and which culture controls it offers.
(User, 2026-12-10.)

## Web UI: charts and overview from metadata, not from script names
`web/app/reactor/dashboard.js:10-31` and `web/app/pages/overview.js:34-57`
name `cycle.*`, `thermostat.target`, `temp.*` and `od_calibration.status`;
a custom script's recorded values are never charted. Backend extension:
chart hints in `VarMeta` (e.g. `chart: "Temperatures"`, `overview: true`),
also for `record()` keys such as `cycle.pump1`; the UI then plots every
recorded variable by group. (Post-merge review, 2026-12-10.)

## Web UI: the Calibration tab knows the `od_calibration` script
`web/app/reactor/calibration.js` (whole file) and
`web/app/reactor/controllers.js:128-131` hard-code its variable names, the
status string `waiting_temperature`, `thermostat.thermalized` and the rule
that the cycle refuses to start uncalibrated. Either reduce the tab to the
generic controller panel of that script (which also makes
`od_calibration.stir_level` settable), or let scripts declare such a layout
in their metadata. (Post-merge review, 2026-12-10.)

## `ScriptStatus.active` from the backend
`web/app/states.js:16-20` derives "switched on" as "state is not inactive,
failed or loaded"; any new state would count as on. Add `active: bool` to
`ScriptStatus` (`crates/chibio-api/src/control.rs`). (Post-merge review,
2026-12-10.)

## A stream id (or newest-N mode) for `variable_updates`
`crates/chibio-web/src/stream.rs` calls `records(after_seq = u64::MAX-1)`
only to learn `last_seq` (the last `records` call in chibio-web), and
detects a new experiment by comparing folders, because
`VariableUpdates.last_seq` is never below `after_seq`
(`crates/chibio-control/src/coordinator/control.rs:168-178`). Give
`VariableUpdates` the stream's identity (experiment folder) and a "newest N"
mode. (Post-merge review, 2026-12-10.)

## Release all manual outputs in one call
`web/app/reactor/manual.js:123-139` loops one release per namespace and
builds the list from variable owners. Add `release_manual_all(session)` to
the control API. The same file hard-codes the manual stir level 0.5, the
LED, band, gain and step lists and "about 10 s": serve them (measurement
options, session TTL) from the backend. (Post-merge review, 2026-12-10.)

## Overall health from the backend
`web/app/main.js:67-76` ("System OK / n processes down"),
`web/app/pages/overview.js:68-79` and `web/app/pages/system.js:109-110`
each interpret HAL, run and script states. A `problems` list in
`SystemHealth` would replace all three. (Post-merge review, 2026-12-10.)

## Web UI: alerts and the heater lock on the reactor page
`status.alerts` shows only on the overview card (last two, no time,
`web/app/pages/overview.js:32`); the heater lock only under System →
Actions. The reactor page should show both (`od_calibration` reports refused
zeros as alerts). (Post-merge review, 2026-12-10.)

## Web UI: stale-connection indicator
If the network drops without a TCP close, `EventSource` reports nothing and
the UI keeps showing old values as live. A `clock` event arrives every tick:
show "no data for N s" and set the connection to lost after a few seconds
(`web/app/store.js`, `web/app/main.js`). (Post-merge review, 2026-12-10.)

## Web UI: structure clean-up
Two metadata-driven inputs with different commit rules
(`reactor/calibration.js:27` on blur, `reactor/controllers.js:23` on
change), two "Measure OD" widgets (`reactor/calibration.js`,
`reactor/manual.js:160`), two clock-difference blocks (`main.js:45-55`,
`pages/experiments.js:110-141`), two rename fields with different lengths
(`pages/reactor.js:34`, `pages/experiments.js:179`), `activate`/`setVar`
helpers per file, and a circular import (pages import `href`/`route` from
`main.js`): move the router to its own module. The whole app re-renders
every second because `t_exp` lives in the reactor object (`store.js`,
`clock`): keep it in its own signal. `pages/experiments.js:31, 108` repeat
the backend's limits for notes and names. docs/UI-REDESIGN.md §5.2 and §6
name endpoints and files that differ from what was built. (Post-merge
review, 2026-12-10.)

## chibio-web: unused routes
`/reactors`, `/reactors/{id}`, `GET /variables`, `/scripts`,
`/scripts/{name}/state`, `/time`, `/experiments/current`,
`/experiments/export`, `/export/{file}` and `/health` in
`crates/chibio-web/src/api.rs` are used by neither the UI nor `chibioctl`;
`Guarded::serialise` and the `serial` mutexes in `backend.rs` are unused.
Remove them or document them as the HTTP API. (Post-merge review,
2026-12-10.)

## Backend simplifications
From docs/UI-BACKEND-REVIEW.md ("Simplification candidates") or found
since; none changes behaviour. Paths are under `crates/chibio-control/src/`
unless a crate is named. (Post-merge review, 2026-12-10.)
* `open_existing` reads every record of the run to keep the last 1000
  (`coordinator/mod.rs:1068-1088`): read the last `TAIL_LEN` directly
  (`DbReader::tail`, today used by one test only).
* A join compiles every script three times (`coordinator/library.rs:201`,
  `coordinator/mod.rs:1420`, `runtime/host.rs:371`).
* The checkpoint blob keeps the file-era structure: three `schema` fields,
  `ScriptStateFile`, `VarsFile`, `check_schemas`,
  `RunCheckpoint.last_flushed_seq` (`chibio-api/src/data.rs`,
  `chibio-store-read/src/checkpoint.rs`). Contract change.
* The current-experiment pointer file is a cache of "newest experiment
  without `ended`" with its own repair path
  (`storage/experiment.rs:270-339`); with it gone, the crash-injection `Io`
  layer (`storage/io.rs`, 249 lines) wraps almost nothing.
* The OD formula exists three times (`adapters/measure.rs:50`,
  `scripts/std/cycle.rhai:453`, `scripts/std/od_calibration.rhai:121`; the
  last is called by a test only), and the coordinator reads
  `od_calibration.zero` by name for manual OD readings
  (`coordinator/mod.rs:1470-1490`).
* `persist.zero` / `persist.calibrated` in
  `scripts/std/od_calibration.rhai:106-107` are written and never read (a
  test asserts the state shape).
* `history_range` / `history_range_with`
  (`chibio-store-read/src/history.rs:186-210`) are used by
  `storage/db/history_tests.rs` only; `storage/history.rs` `from_db` is
  `with_tail` with an empty tail.
* `guarded()` (`chibio-store-read/src/history.rs:56`) spawns a watchdog
  thread per statement.
* `coordinator/served.rs` runs API calls on an extra thread for a case the
  RPC client now handles itself (`chibio-rpc/src/client.rs:368-395`).
* `Reactor::stop_pumps` (`chibio-api/src/hal.rs:785`) is called by the dev
  client only; `chibio-hal-client` overlaps `chibioctl hal`. Contract
  change.
* Civil-date arithmetic twice (`storage/export.rs:163-180`,
  `chibio-api/src/time.rs:74`); timesync flag probe twice
  (`coordinator/trust.rs:55-78`, `chibio-supervisor/src/trust.rs:35-50`).
* `RuntimeEnv` and `Env` carry the same seven fields
  (`runtime/mod.rs:158-268`); `StorageConfig` derives serde but is never
  read from a file; `flush_due_at` / `next_flush` compute the same time
  (`coordinator/sink.rs:469-479`); `manual_renew` / `manual_keepalive`
  compute the same deadline (`coordinator/manual.rs`).
* Test-only accessors in production code: `Store::declare`, `contains`,
  `setpoint_cap`; `ScriptHost::is_running`, `active_scripts`;
  `MemoryRecorder`; `DbReader::{segments, run_config, last_seq}`.

## CI: full simulated run with turbidostat and two zigzags
`scripts/ci/sim-smoke.sh` only runs the thermostat and checks that variables
update, records appear and the experiment exports. The run the user wants in
CI: thermostat on, wait until the temperature is close to the target,
`chibioctl sim inoculate`, activate `cycle` with turbidostat and zigzag, and
check on accelerated time that the control loop works for two zigzags (OD
rises to the upper zigzag target, dilution brings it down, twice). It does
not fit the CI budget (1-2 min) today: the stack runs on the system clock
only, and `od_calibration` first waits for `thermostat.thermalized` (300 s
hold within 0.5 °C) and then ~10 readings, so the start alone takes over
5 minutes; the cycle then runs once a minute. What is missing: either time
acceleration for the whole stack (supervisor, HAL and reactors on a shared
`VirtualClock`), or `chibioctl script test` options to start from a
calibrated, inoculated vial (`--initial-od`, a way to set
`od_calibration.zero` / `calibrated`) so the cycle's turbidostat and zigzag
can be asserted in-process on virtual time (hours in seconds), as the
`standard_experiment_*` tests do in `chibio-control`. (CI session,
2026-12-10.)
