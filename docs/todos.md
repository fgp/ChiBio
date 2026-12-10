# Todos

Future enhancements, simplifications, missing tests and postponed work.
Suspected bugs in the current code are in [openissues.md](openissues.md).
Entries that change a shared contract (`chibio-api`) say so or are obvious
from the text; those need the user's sign-off (CLAUDE.md).

## Before production use

### Cutover: retire the legacy stack on the device
Partly done. The legacy service was renamed to `chibio-legacy.service` and
disabled on 2026-12-10, so the device boots with neither stack running;
`deploy/chibio-control.service` and `deploy/chibio-web.service` are
installed there but disabled. Left to do, each step with the user's
permission: enable the two units, test the
rollback (disable the new units, enable the old one), update `/root/chibio` from `legacy` to `master` (done in
the repository on 2026-12-10: `master` = new software, `legacy` = old).
The procedure is not written down yet;
it belongs in docs/usermanual.md, "System setup notes". (Refactoring plan
§8, 2026-12-09.)

### Exercise set-points above 35 °C on the device
The limits are the legacy ones (cap 50 °C, cut-off 52 °C) since 2026-12-10,
but set-points above 35 °C have not been exercised. They need the user
present.

### Device tests that need the user
Still open from the on-device validation
(docs/measurements/validation-2026-12-09.md, "Not yet done"):
* a short real run with water or medium, pumps connected (optionally with a
  pull-the-plug test of the database);
* supervised unplug tests (power, cable, both) of one reactor while the
  other runs: jam detection, multiplexer reset, slot quarantine, resume
  after re-plugging. Until then single-reactor power loss is tested only on
  `FakeBus` and the simulator;
* reactor crash patterns on hardware (NACKs, stuck values, chip resets, a
  reactor holding the bus), as far as they can be provoked;
* the workflow of the web UI on the device (add reactor, thermostat,
  calibrate, start cycle, end, export), with a tablet, and `chibio-web`'s
  binary size and memory. No such run is recorded.
(Refactoring plan and UI redesign, 2026-12-09.)

### Compare legacy and rewrite side by side before cutover
The plan's mitigation against a drifting turbidostat was "characterisation
vectors, and a side-by-side simulated comparison before cutover". The
vectors exist (`regulate_od`, `regulate_od_random`, `zigzag`, `thermostat`);
a comparison of whole runs (legacy `app.py` in the harness against the
scripts on the simulator, same culture) does not. The known differences in
control output are listed in docs/looseends.md, "Control deviations from
legacy"; each needs a decision before cutover. (Refactoring plan §11,
2026-12-09.)

### Review chemostat mode
The chemostat mode needs a review as a whole; pump 1 dripping into the OD
measurement is probably a bug (user, 2026-12-10). What is known:
* Legacy restarts pump 1's slow PWM every cycle (`SetOutputOn(M,'Pump1',1)`,
  app.py:2051): the pump runs `63 s × rate` right after the regulation
  step, once per 60 s cycle, while the stirrer is off. Ours writes
  `pump1.rate` every cycle (`scripts/std/cycle.rhai:514`), but the adapter
  restarts the slow PWM only when the rate or period changed
  (`crates/chibio-control/src/adapters/mod.rs:1089`); otherwise it repeats
  on its own 63 s grid.
* With a constant rate (chemostat always; turbidostat while pump 1 sits at
  its 0.02 clamp) the inflow is therefore 60/63 of legacy's (−4.8 %), and
  the pulse drifts by 3 s per cycle, so about every 20 cycles it falls into
  the settling time and the OD measurement.
* `min_mix_s` (default 20 s) lengthens chemostat cycles beyond 60 s when
  `chemostat_p1` is above about 0.1; legacy's cycle stayed at 60 s up to
  about 0.18.
* Above about 0.65 the inflow exceeds the outflow (docs/openissues.md), and
  the option's unit and maximum are open ("Chemostat option" below), as is
  the outflow rule `pump2 = 4 × pump1 + 0.07`.
(Post-merge review and user, 2026-12-10.)

### Chemostat option: a maximum, or a dilution rate
`cycle.chemostat_p1` is a raw pump duty in [0, 1] with no physical check
(`scripts/std/cycle.rhai:138`); see docs/openissues.md for what a high
value does. Either give it a maximum derived from the cycle (period 60 s,
measurement ≤ 12 s, `min_mix_s` 20 s → pump 2 duty ≤ 0.36 → p1 ≤ 0.07,
D ≈ 13/h at the nominal flow), or make the option a dilution rate D (1/h)
and derive the pump time from a per-pump flow calibration (ml/s),
`t = D·V·T / (3600·flow)`. The second needs the measured flow of each pump
and is a deviation from legacy's raw duty. Needs the user's decision.
(Script-sleeps analysis §5.2 and decision D2, 2026-12-09; still open in the
events design, 2026-12-09.)

### Flash write volume is above the goal
Measured ≈ 174 MB/day per reactor (goal ≤ 100; the 24 h soak was ended
after 37 min), and not re-measured after the last change of the storage
layout (checkpoint in every commit, WAL checkpoint every 15 min), which
saves 35 % of the page writes on the host. To do: a 24 h soak with
`tools/validation/stats.py`, then decide on the levers: commit records less
often than every 60 s (`StorageConfig.flush_interval_s`,
`crates/chibio-control/src/storage/mod.rs:61`), one writer per experiment,
or ext4 mount options (`commit=`, `lazytime`; outside `/root/chibio`, needs
permission). See docs/looseends.md, "Flash writes: what was measured and why the design is as it is". (SQLite storage plan
§15–16, 2026-12-09.)

## Control scripts

### `cycle.rhai`: inline the regulation, helpers with plain parameters
`scripts/std/cycle.rhai:225` `fn zigzag_step(i)` and `:256`
`fn regulate_od(i)` take one map argument (fields listed in the comments at
`:222-224` and `:249-255`) and return a map; `regulate_step(n, od)`
(`:370-399`) only packs `persist`, `state` and the options into that map
and unpacks the result. The script guideline (docs/controlscripts.md, "How
to write a script") asks for logic inlined in the handlers, and helpers
with plain parameters only where needed. Restructure the script after the
model of `scripts/std/thermostat.rhai` (one handler, `:57`, no helpers),
without changing the control output. The vector tests call both functions
by name with a map
(`crates/chibio-control/src/runtime/tests/std_scripts.rs:164, 235, 260-266,
554`) and must be changed with it (e.g. drive the handler through the
mocked store). The same pattern is in `od_from_raw(i)` (`cycle.rhai:453`,
`od_calibration.rhai:121`), `zero_from_raw(i)`, `window_stats(i)`,
`settle_test(i)` (`od_calibration.rhai:129, 146, 174`) and the custom
programs' `cN_step(p)` / `dose_step(p)`. (User, 2026-12-10.)

### Split `cycle.rhai` into measurement and regulation
The standard experiment is one script because, when that was decided,
scripts could not react to each other. Named events between scripts exist
now (`cycle.measured` is used by `light` and the custom programs), so a
split into a measuring script and a turbidostat/chemostat script is
possible. Only worth it if users want to replace the regulation alone.
(Refactoring plan D17, 2026-12-09.)

### Scripts activating other scripts
A script can deactivate itself (`deactivate()`), but cannot switch another
script on (e.g. `od_calibration` starting `cycle` when it has settled).
Not needed so far. (UI backend B1, 2026-12-09.)

### Units for the fluorescence exports
`cycle.fpN_base`, `fpN_emit1` and `fpN_emit2` have no unit
(`scripts/std/cycle.rhai:189-197`); "counts" and "ratio to base" would
help. (Web session, 2026-12-10.)

### Sample rows: none for a handler run that changed nothing
Every successful handler run writes a sample row of all recorded variables
(`crates/chibio-control/src/coordinator/sink.rs:595-600`). With the
cycle's 5 s tick and `light`'s 2 s tick that is 15–45 rows per minute per
reactor instead of about 4, nearly all of them repeats. They set the size
of the database, the CSV, the history queries and the join. Write the
automatic sample only for a run that wrote a variable or called
`record()`. (Events review, minor 8, and UI backend spec review, minor 14,
2026-12-09.)

### Events in the records
Named events between scripts and timed-action completions are not written
to the records (`crates/chibio-control/src/runtime/host.rs:1254-1264`), so
a lost or late `cycle.pumpout_done` can only be inferred from the cycle's
"delayed" warning. (Documentation clean-up, 2026-12-10.)

## Web UI and web service

### Web UI: event log view
The web UI has no events tab: the UI holds no business logic and does not
read records or event logs (CLAUDE.md, "Design assumptions"). A log view of
a reactor's non-sample records (events, script logs, warnings) is wanted
later. The reactor's `records` call already filters by kind, event name and
source and pages backwards (`RecordQuery.before_seq`, `RecordFilter`,
`crates/chibio-api/src/control.rs:451-475`); `chibioctl` uses it. Missing
for a display API: an HTTP route in `chibio-web`, a live tail, and the list
of distinct names and sources per experiment, so that the UI only displays
what it gets. (User, 2026-12-09; reworded 2026-12-10.)

### Web UI: charts and overview from metadata, not from script names
`web/app/reactor/dashboard.js:10-31` and `web/app/pages/overview.js:34-57`
name `cycle.*`, `thermostat.target`, `temp.*` and `od_calibration.status`;
a custom script's recorded values are never charted. Backend extension:
chart hints in `VarMeta` (e.g. `chart: "Temperatures"`, `overview: true`),
also for `record()` keys such as `cycle.pump1`; the UI then plots every
recorded variable by group. (Post-merge review, 2026-12-10.)

### Web UI: the Calibration tab knows the `od_calibration` script
`web/app/reactor/calibration.js` (whole file) and
`web/app/reactor/controllers.js:128-131` hard-code its variable names, the
status string `waiting_temperature`, `thermostat.thermalized` and the rule
that the cycle refuses to start uncalibrated. Either reduce the tab to the
generic controller panel of that script (which also makes
`od_calibration.stir_level` settable), or let scripts declare such a layout
in their metadata. (Post-merge review, 2026-12-10.)

### Web UI: show the full calibration result
The "Calibration of this experiment" frame of the Calibration tab
(`Result` in `web/app/reactor/calibration.js`) shows only the zero,
labelled "raw reading of the blank". It should show three values:

* the calibration OD: the true OD entered by the user;
* the raw reading that corresponds to it: the mean measured when the
  calibration was accepted;
* the raw zero point computed from these two, i.e. the raw reading for
  OD 0 (the same as the measured one only if the calibration OD is 0).

All three must be copied when the calibration is accepted: changing the
option `od_calibration.true_od` later must have no effect on them. The zero
already is (`persist.zero`); the other two go only into the record. Needed
in `scripts/std/od_calibration.rhai`: export both and persist them like
`zero`, so that they survive a restart. (User, 2026-12-10.)

### Web UI: say why the calibration waits
`od_calibration` waits for `thermostat.thermalized` and so waits forever
when the thermostat is off (`scripts/std/od_calibration.rhai`, header); the
Calibration tab shows "waiting temperature" without a hint. Needs the
script to export the reason (the UI holds no such rule).
(Documentation clean-up, 2026-12-10.)

### Web UI: alerts and the heater lock on the reactor page
`status.alerts` shows only on the overview card (last two, no time,
`web/app/pages/overview.js:32`); the heater lock only under System →
Actions. The reactor page should show both (`od_calibration` reports refused
zeros as alerts). (Post-merge review, 2026-12-10.)

### Web UI: stale-connection indicator
If the network drops without a TCP close, `EventSource` reports nothing and
the UI keeps showing old values as live. A `clock` event arrives every tick:
show "no data for N s" and set the connection to lost after a few seconds
(`web/app/store.js`, `web/app/main.js`). (Post-merge review, 2026-12-10.)

### Web UI: features planned and not built
From the feature list of the UI redesign, checked against `web/app/`:
* download of all data of an experiment as one zip file (User,
  2026-12-10);
* bulk actions on several reactor cards (add, switch a controller,
  calibrate, all off, set a value), including calibrating several reactors
  at once;
* copy a setup to other reactors; saved setups reusable across experiments;
* custom inline scripts (upload or paste) in the setup (`RunConfig` supports
  `Inline` sources; `web/app/reactor/setup.js` offers library scripts only);
* calibration history per reactor (the `od_calibration` records); editing
  `od.cal_a` / `od.cal_b`;
* compare reactors on one chart; manual measurements as points on the
  charts; gaps marked on the charts (`web/app/reactor/chart.js:56` draws
  through them, `spanGaps: true`; tentative times show only as a banner,
  `web/app/reactor/dashboard.js:143`);
* script diagnostics: timers, last run, error line and column (the
  Controllers panel shows state and the last error message only,
  `web/app/reactor/controllers.js:149-150`); script source view and the
  committed `persist`/`state` maps;
* "takes effect at the end of the next cycle" hints for options (needs
  metadata from the scripts);
* browser notifications; a dark theme; a layout for tablets
  (`web/app/style.css` has no media queries).
Decided against: manual heater, authentication, multi-point OD
calibration, device characterisation in the UI. (UI redesign §3,
2026-12-09.)

### Web UI: structure clean-up
Two metadata-driven input components (`OptionField`,
`reactor/calibration.js:27`; `Field`, `reactor/controllers.js:23`), two
"Measure OD" widgets (`reactor/calibration.js`, `reactor/manual.js:160`),
two clock-difference blocks (`main.js:44-55`, `pages/experiments.js:105-141`),
two rename fields with different lengths (`pages/reactor.js:34`,
`pages/experiments.js:179`), `activate`/`setVar` helpers per file, and a
circular import (seven modules import `href` or `confirmTimeDialog` from
`main.js`): move the router to its own module. The whole app re-renders
every second because `t_exp` lives in the reactor object (`store.js:56,
129-131`): keep it in its own signal. `pages/experiments.js:31, 108` repeat
the backend's limits for notes and names. (Post-merge review, 2026-12-10.)

### Simulated experiments from the web UI
Users who change a control script should be able to try it on a simulated
experiment in accelerated time and watch it in the web UI, and to act on the
simulated culture while it runs: inoculate, dilute and so on. Today the
simulator is a developer tool: it is chosen when the stack starts, and the
culture is changed only through `chibioctl sim …` (e.g. `sim inoculate`,
backed by `HalAdmin::sim_set_od`); `chibioctl script test <file> --sim
<duration>` runs a script in-process without the UI. Needs a decision on
how a simulated experiment is started next to (or instead of) the real
hardware, how the UI shows that it is simulated, and which culture controls
it offers. (User, 2026-12-10.)

### Browser connection limit for the live stream
Each browser tab holds one SSE connection, and browsers allow 6 connections
per host over HTTP/1.1: with 6 or more tabs open on the device, further tabs
hang. Options: HTTP/2 (needs TLS in browsers), or one shared stream per
browser across its tabs (BroadcastChannel; note that a manual session is
tied to a stream connection). Needs a decision. (Web session, 2026-12-10.)

### chibio-web: unused routes
`/reactors`, `/reactors/{id}`, `GET /variables`, `/scripts`,
`/scripts/{name}/state`, `/time`, `/experiments/current`,
`/experiments/export`, `/export/{file}` and `/health` in
`crates/chibio-web/src/api.rs` are used by neither the UI nor `chibioctl`;
`Guarded::serialise` and the `serial` mutexes in `backend.rs` are unused.
Remove them or document them as the HTTP API. (Post-merge review,
2026-12-10.)

### chibio-web: asset caching and typed API
Planned for the frontend and not built: precompressed assets and ETags for
the embedded `web/` files (`crates/chibio-web/src/assets.rs`), and
TypeScript declarations generated from the Rust API types for a
`tsc --checkJs` development check. Both optional. (UI redesign §6,
2026-12-09.)

### Web: the urgent lane has one guard per connection
`URGENT_GUARDS` = 1 (`crates/chibio-web/src/backend.rs:37`): while one
`deactivate_all` / `release_manual` is in flight on a reactor, a second
urgent request waits and fails with `unavailable` after 5 s
(`ACQUIRE_TIMEOUT`). Deactivation no longer waits for script threads, so
the guard is normally held briefly; revisit if urgent calls are seen to
fail. Two guards do not fit the 32-requests-in-flight limit as it stands.
(Concurrency fix review, C17 web row, 2026-12-09.)

## Control API and backend

### Reboot the device when nothing else helps
The supervisor could reboot the device (a) when the bus has been unusable for
longer than X s (`BusHealth::unusable_for`), or (b) when the HAL still does
not report after a few restarts (counting again from zero once it has
reported normally for a while). Case (b) includes a HAL that cannot be
killed because it is stuck in the kernel. Leaving the reactors off until
someone notices is no option: cultures spoil quickly. (User, 2026-12-10.)

### `ScriptStatus.active` from the backend
`web/app/states.js:16-20` derives "switched on" as "state is not inactive,
failed or loaded"; any new state would count as on. Add `active: bool` to
`ScriptStatus` (`crates/chibio-api/src/control.rs:189`). (Post-merge
review, 2026-12-10.)

### A stream id (or newest-N mode) for `variable_updates`
`crates/chibio-web/src/stream.rs:185` calls `records(after_seq =
u64::MAX-1)` only to learn `last_seq` (the last `records` call in
chibio-web), and detects a new experiment by comparing folders (`:203-205`),
because `VariableUpdates.last_seq` is never below `after_seq`
(`crates/chibio-control/src/coordinator/control.rs:163-176`). Give
`VariableUpdates` the stream's identity (experiment folder) and a "newest N"
mode. (Post-merge review, 2026-12-10.)

### Release all manual outputs in one call
`web/app/reactor/manual.js:123-139` loops one release per namespace and
builds the list from variable owners. Add `release_manual_all(session)` to
the control API. The same file hard-codes the manual stir level 0.5
(`:68`), the LED, band, gain and step lists and "about 10 s" (`:222`):
serve them (measurement options, session TTL) from the backend.
(Post-merge review, 2026-12-10.)

### Overall health from the backend
`web/app/main.js:67-76` ("System OK / n processes down"),
`web/app/pages/overview.js:68-79` and `web/app/pages/system.js:109-110`
each interpret HAL, run and script states. A `problems` list in
`SystemHealth` would replace all three. (Post-merge review, 2026-12-10.)

### Variable metadata: declaration order
The `variables` snapshot is sorted by name, so the UI takes the field order
from the library listing, which lists options before exports; groups then
come out in the wrong order (e.g. thermostat's "At target" before
"Temperature"). Add an `order` to `VarMeta`
(`crates/chibio-api/src/vars.rs`), or order groups by first declaration
across options and exports. (Web session, 2026-12-10.)

### Readable owner in `ResourceBusy` for manual sessions
The message reads "pump2 is controlled by manual:web-14eeb8-…"
(`crates/chibio-api/src/control.rs:46`). A wording for people ("another
browser page (manual control)") would be better for display; keep `owner`
as it is. (Web session, 2026-12-10.)

### Alerts: clearing and persistence
Alerts (`crates/chibio-control/src/coordinator/sink.rs`, `MAX_ALERTS` 20)
are never cleared (except "heater locked", which goes with the lock) and
not persisted: a stale "run paused" stays until 20
newer alerts push it out, and a restart of the reactor process forgets
them. (Documentation clean-up, 2026-12-10.)

### HAL-timed manual doses
Manual outputs are plain on/off/value; a timed manual pump dose is timed by
the browser, and after a browser crash the pump runs until the manual
session expires (`CoordinatorConfig::manual_session_ttl`, 10 s). If exact
manual doses are needed, add a manual call that uses the HAL's timed
`pump_run`. (UI backend B8, 2026-12-09.)

### Clock discrepancy in the data
When NTP corrects a user-confirmed time, the supervisor only logs it
(`crates/chibio-supervisor/src/supervisor.rs:953-960`); the planned
`clock_discrepancy` event record in the reactors' data streams is not
written, because no RPC carries it to the reactors. Timestamps recorded
between the confirmation and the correction stay off by the logged delta,
with no trace of it in the experiment's data. (State specification §13,
2026-12-09.)

### Notifications on faults
Nothing tells the user about a faulted or quarantined reactor, a failed
script or a tripped heater lock unless the web page is open (banners,
`status.alerts`). A notification hook (mail, chat webhook) outside the bus
path, with short timeouts, was recommended from the fork's experience.
(Fork robustness research §6, 2026-12-09.)

### Lifecycle calls should use the request's real deadline
`Served` computes the time after which a queued `join` /
`join_experiment` does nothing from the default deadline of the method
group, counted from when the handler starts
(`crates/chibio-control/src/coordinator/served.rs:55-57, 94, 124`), not
from the caller's deadline. The supervisor calls `join_experiment` with
10 s (`crates/chibio-supervisor/src/supervisor.rs:1319`), the reactor
honours 120 s, so a join the supervisor gave up on can still run (the
reconcile poll repairs the result). `chibio_clock::request_deadline()`
exists; the RPC server could set it for `Run::Always` handlers too.
(Concurrency fix review, C14, 2026-12-09.)

### Rescan coalescing does not share errors
`Coalescer::run` stores only successful results
(`crates/chibio-supervisor/src/supervisor.rs:79-91`): N callers queued
behind a failing scan each run their own failing scan (up to 60 s each).
(Concurrency fix review, C17 rescan row, 2026-12-09.)

### Safety RPC requests: fall back to the blocking pool when no thread can be spawned
`blocking()` returns `Unavailable` when the dedicated safety thread cannot
be spawned (`crates/chibio-rpc/src/server.rs:105-107`); above the cap of 64
it already falls back to the blocking pool. A failed spawn should do the
same, so `release`, `all_off` and zero-writes are never refused for lack of
a thread.
(Concurrency fix review, nice to have for C4, 2026-12-09.)

### Stuck-executor message prints the wrong duration
`gate()` reports "executor ... stuck in ... for N s" with `busy_for` (the
length of the job, `crates/chibio-hal-core/src/lib.rs:604-610`), but the
rule is now "no heartbeat for `executor_stuck_after`". Print the quiet time.
The thread table in the same file (`lib.rs:17`) still lists a "stale-IR
rule" for `hal-safety`; that rule no longer exists.
(Timing fix review N4, 2026-12-09.)

### Scan confirmation sleep ignores the stop signal
`do_scan` sleeps `scan_confirm_delay` with `clock.sleep`
(`crates/chibio-hal-core/src/scan.rs:179`) and checks `shutting_down` only
afterwards: up to 0.3 s per confirmation at shutdown. Use the interruptible
wait. Tests that call `scan()` from the thread that advances a virtual
clock must set `scan_confirm_probes: 0` or drive the clock, else they hang.
(Timing fix review M1/N5, 2026-12-09.)

### HAL: an urgency flag instead of a job-name compare
`crates/chibio-hal-core/src/executor.rs`, `Exec::push`:
`urgent = front && name == "safety_pass"`. (Documentation clean-up,
2026-12-10.)

## Simplifications and clean-up

### Backend simplifications
From the review of the UI backend changes ("Simplification candidates")
or found since; none changes behaviour. Paths are under `crates/chibio-control/src/`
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

### One experiment-time clock instead of two
Experiment time is kept twice and held in step by hand: the runtime's
`Timeline` (`crates/chibio-control/src/runtime/mod.rs:208-236`) and the
sink's `Stream` (`crates/chibio-control/src/coordinator/sink.rs:59-68`);
a clock confirmation shifts both (`coordinator/mod.rs:899-905`). One
shared timeline would remove a class of drift bugs.
(Independent review S8, 2026-12-09.)

### RPC: generate the blocking facades
Every RPC method is written out several times: the `chibio-api` trait,
`chibio-rpc/src/service.rs`, the server impl, the `async_client!` list
and a hand-written blocking facade method
(`crates/chibio-rpc/src/client.rs:459` onwards, about 80 methods). Generate
the facades from the `async_client!` list (≈ −200 lines, no behaviour
change). (Independent review S4, 2026-12-09.)

### Configuration nobody sets
The runtime `Limits` (`crates/chibio-control/src/runtime/mod.rs:63-98`),
the supervisor's interval and time-out flags
(`crates/chibio-supervisor/src/main.rs:74-96`; set only by tests) and the
reactor's `--no-supervisor` / `--hal-socket`
(`crates/chibio-control/src/main.rs:57-64`) could be constants or
test-only overrides. Low priority. (Independent review S14, 2026-12-09.)

### Stale comments and small clean-ups in the code
Found while the documents were rewritten; none affects behaviour.
* `crates/chibio-hal-core/src/lib.rs:17` still names "the stale-IR rule"
  (removed); the stuck-executor rule is "no progress", not "busy".
* `crates/chibio-api/src/hal.rs:358, 792` and `backend.rs` say 2.78 ms per
  integration step; the driver uses 2.8 ms as legacy does
  (`crates/chibio-hal/src/drivers/as7341.rs:107`).
* `HalAdmin::reprobe_slot` (`crates/chibio-api/src/hal.rs:825-831`) says a
  successful probe re-initialises the reactor; a `Ready` reactor in the
  same slot is left alone (`crates/chibio-hal-core/src/scan.rs:349`).
* The module doc of `crates/chibio-hal/src/server.rs` puts "refuse if a HAL
  already answers" before opening I2C/GPIO; the code opens the hardware
  first.
* `crates/chibio-api/src/data.rs:63-66` ("a sample at least once per
  minute": there is no periodic sample) and `events::DEVICE_READY`
  (`gap_s` is not written); `ClockTrust::Unconfirmed` in `time.rs`.
* `crates/chibio-control/src/coordinator/mod.rs:13, 174, 1036` describe an
  in-memory history that no longer exists; the module doc, `Run.config`,
  `join_by` and `ScriptHost::status` still say "start" / "stop";
  `storage/db/reactor.rs:36` ("last record is the time base").
* `crates/chibio-control/src/main.rs:31-33`: the comment "How long a clean
  shutdown may take" sits on `HAL_POLL_DEADLINE`.
* `sleep` is still mentioned as a blocking call in
  `crates/chibio-api/src/control.rs:170`, `runtime/engine.rs` (module doc,
  `request_stop`) and `runtime/mod.rs` ("compute between runtime calls");
  `runtime/tests/std_scripts.rs:3-5` names a `thermostat_step` function.
* `ControlService::rescan` says "Deadline 35 s" (it is 60 s);
  `ExperimentInfo.db_path` and the module doc of `chibio-store-read` say
  that `chibio-web` opens the database (it never does).
* `chibioctl reactor join --std` help says thermostat + cycle; the standard
  set also has `od_calibration`.
* `deploy/chibio-web.service` says the web service talks only to the
  supervisor's socket; it also uses the reactor sockets.
* Dead branches: the invalid-LED warning in `scripts/std/light.rhai:74-77`
  and the mode check in `scripts/std/cycle.rhai:511-513` (`choices` is
  enforced). The header of `cycle.rhai` lists "time between measurements is
  start to start" twice.
* `record_dropped` is a string literal
  (`crates/chibio-control/src/coordinator/sink.rs:379`) without a constant
  in `chibio_api::data::events`; `WAL_LIMIT_BYTES` is used by a test only;
  `legacy_running()` (`crates/chibio-hal/src/hwlock.rs:17-28`) matches any
  process with "gunicorn" in argv[0] or an argument ending in `app.py`.
(Documentation clean-up, 2026-12-10.)

### Remove the legacy code from the tree
After a period of stable running. In the repo root: `app.py`, `cb.sh`,
`setup.sh`, `Adafruit_BBIO-1.2.0.tar.gz` and `README.md` (still the legacy
text). What depends on them:
* `app.py`: `tools/legacy_harness/harness.py:30` loads it unmodified to
  regenerate `tests/fixtures/golden/*.json` and `tests/fixtures/vectors/*.json`.
  The fixtures are checked in, and the Rust tests read only the fixtures
  (`crates/chibio-hal/tests/golden.rs`, `crates/chibio-hal/src/drivers/mod.rs`,
  `crates/chibio-control/src/runtime/tests/std_scripts.rs`). Removing
  `app.py` therefore freezes the fixtures: keep `app.py` (or a copy under
  `tools/legacy_harness/`) as long as new vectors may be wanted. It is also
  the reference for "close to legacy" (CLAUDE.md); the `legacy` branch keeps it.
* `cb.sh`, `setup.sh`, the Adafruit tarball: nothing in the new stack. They
  install and start the legacy service; `setup.sh:15-16` copies `static/`
  and `templates/`, which are already removed on this branch, so it no
  longer works from this tree.
* `tests/fixtures/` and `tools/legacy_harness/` stay (golden and
  characterisation tests).
(Refactoring plan §8, 2026-12-09.)

## Tests and tooling

### Continuous integration
The plan assumed CI running `cargo test`, `clippy` and the fixtures; there
is no CI configuration in the repository (no `.github/`). Tests run by hand
on the host and with `deploy/device-test.sh` on the device. Some tests are
load-sensitive (docs/openissues.md, "Load-dependent test hangs"), which a
CI runner would have to cope with. (Refactoring plan §11, 2026-12-09.)

### Full-stack tests: web service and a faulted reactor
`crates/chibio-supervisor/tests/full_stack.rs` starts the supervisor, the
simulator HAL and two reactors, and kills each of them. Planned and missing:
`chibio-web` as a real process in that stack (its tests in
`crates/chibio-web/tests/` run against fake supervisor and reactor
servers; killing the web service is not tested), and a reactor that goes
`Faulted` in the full stack while the others continue (covered at the HAL
level only: `crates/chibio-hal/tests/server_sim.rs`,
`a_jammed_slot_is_quarantined_and_reprobed`). There is no automated test of
the browser UI; it was checked by hand on the simulator. (Refactoring plan
§7, 2026-12-09.)

### HAL safety tests on `FakeBus`
The safety specification asked for a test of every lease, interlock,
envelope and fault rule "on `FakeBus` and on the simulator". The rules are
tested in `crates/chibio-hal-core/tests/` against a mock backend
(`tests/common/mod.rs:136`), a subset on the simulator
(`sim_virtual.rs`), and the real drivers under the core in one test
(`crates/chibio-hal/tests/core_integration.rs`). Decide whether that is
enough or whether the interlock and jam-escalation tests should also run
over `FakeBus`. (Safety specification §10, 2026-12-09.)

### Missing tests
Not covered by a test as far as checked (only the first four were
re-checked against the test names): the join of a long record stream
(time and peak memory; see docs/openissues.md); the 1000-event queue
overflow; action-tag reuse across reactor processes; a HAL restart and
`truncated` in the completion thread; events while paused and events to a
script whose last run failed; in the HAL, a failed start or stop write of a tagged
action, the watchdog pause and re-initialisation with tagged actions, a
pulse during `measure_spectrum`, concurrent `wait_events` pollers and
shutdown waking a poller; in the interlock, `high_reads` across heater
off/on; the thermostat's blind mode with `cycle` pumping.
(Events review, minor 19, and independent review §6, 2026-12-09.)

### Missing concurrency and timing tests
Recommended by the reviews and not present:
- HAL property test on the virtual clock: random interleavings of acquire,
  renew, release, `set_outputs(HEAT)`, lease/TTL expiry, interlock trip,
  `all_off`, pause, with injected write latency; after quiescence plus two
  ticks the simulated level equals the HAL's desired level, and HEAT is 0
  whenever the interlock is locked or no live lease covers it.
- Reactor stress on the system clock: `status()` at 1 kHz from four threads
  alongside activate/deactivate cycles and a 10 ms handler, with a bound on
  status latency.
- HAL: a write completing during the watchdog pause is marked unconfirmed
  (the existing test skips its assertion when the re-init already ran);
  `reinit_at` cancelled when the watchdog stops again; the `init_device`
  re-check after `sb.init()`; `ScanGuard` clearing `st.scan` on unwind.
- RPC: 600 timed-out `set_outputs` behind a stuck executor while `health`
  and `all_off` of another device still answer.
- Reactor: a poll test with a slow (blocking) `info()` rather than instant
  errors; a `sleep`/handler whose deadline falls inside a pause; the
  `main.rs` shutdown path (second signal, 25 s bound); the deadline mapping
  in `Served`; a `health()` that fails once while `info()` succeeds (the
  real safety cap is applied at the next poll).
- Supervisor: `restart_reactor` when the old process does not die after
  SIGKILL; `end_experiment` against a concurrent name change; SIGTERM ->
  SIGKILL escalation for the HAL child; a reactor whose `status()` blocks.
(Concurrency review section 6 and both fix reviews, 2026-12-09.)

### Move the HAL-core scenario tests to the virtual clock
`crates/chibio-hal-core/tests/{leases_envelope,interlock_spectrum,
jam_escalation,faults_scan,unconfirmed_off,concurrency_fixes,timing_hal}.rs`
run the core on `SystemClock` with thresholds scaled down (`fast_config`,
`tests/common/mod.rs:413-`: watchdog 10/30 ms, stuck and bus-fault
thresholds of a few hundred ms). A scheduler stall of 0.4-0.6 s changes the
scenario. `HalCore` and the mock already take a `Clock`
(`sim_virtual.rs`, `precise_timing.rs`, `completions.rs` show the pattern):
with virtual time the tests can use the production thresholds, assert exact
times and run in milliseconds. Calls from the test thread need a `Hold` or
`advance` discipline.
(Timing review section 5.2 item 1, 2026-12-09.)

### Remaining real-time assertions in tests
Still present and load-dependent:
- `chibio-hal-core/tests/jam_escalation.rs:100`, `faults_scan.rs:423`:
  "last watchdog toggle less than 100 ms ago" with a 40 ms period;
  `faults_scan.rs:350`: 20 reads within 300 ms; `faults_scan.rs` back-off
  test: "exactly two probes" in a fixed window.
- `eventually` budgets of 100-1000 ms in about 20 places in
  `chibio-hal-core/tests`; they cost time only on failure: use 10 s, or one
  constant scaled by an environment variable.
- Negative assertions on real time ("no power cycle within 800 ms") pass
  vacuously on a slow machine; keep them only on the virtual clock.
- `chibio-rpc/tests/latency.rs:104`: median < 20 ms gates the suite; it is
  a benchmark: mark it `#[ignore]`.
- `chibio-rpc/tests/transport.rs:114,120,159,187,312`: upper bounds of
  0.5-1.5 s; assert the error kind or "before 5 x deadline".
- `chibio-control/src/runtime/tests/failures.rs:246`: "failed within
  2.5 s" on the system clock.
- `chibio-supervisor/tests/full_stack.rs:187-194`: real processes with
  `--ping-interval 1 --max-poll-failures 5` and direct `.unwrap()` on RPCs;
  use the defaults (or 2 s / 15), wrap calls in `wait_for`, and run this
  binary apart from the parallel suite.
Rules: assert order and lower bounds, not durations; wait for the effect
(the logged write), not for the flag that precedes it.
(Timing review section 5, 2026-12-09.)

### Test suite: shared fakes, slow and brittle tests
* Two hand-written fakes each of `ReactorControl` and `ControlService`
  (`crates/chibio-rpc/tests/common/mod.rs`, 907 lines;
  `crates/chibio-web/tests/common/mod.rs`, 1021 lines): one shared
  test-support module would save about 400 lines and stop them drifting
  from the real reactor (that drift hid the stream-restart bug).
* `crates/chibio-hal/src/fake.rs` (717 lines) is a public module of the
  library, so it is compiled into the device binaries
  (`crates/chibio-hal/src/lib.rs:17`): gate it behind a feature.
* `crates/chibio-rpc/tests/latency.rs` (wall-clock assertions) and
  `crates/chibio-supervisor/tests/full_stack.rs` (real processes, real
  time) are the first to fail on a loaded machine; the `chibio-control`
  tests take about 4 min, most of which could run on the virtual clock.
(Independent review §6, 2026-12-09.)

### Debug-build lock-rank check
A thread-local "highest rank held" in the `lock()` helpers that panics on
an out-of-order acquisition would keep the documented lock orders true
mechanically (it would have caught the commit/status deadlock found in
review). The same thread-local can assert "no HAL state lock held" in
`Inner::wait`, the one-shot waits and the backend entry points, as
`gpio::sleep` already does for the bus lock. The lock order is written at
the top of `chibio-hal-core/src/lib.rs` and `runtime/host.rs`; the
coordinator, adapters and supervisor headers describe their rules only in
prose.
(Concurrency review section 5, items 1-2, 2026-12-09.)

### `chibioctl script test`: hardware latencies and long runs
`script test` runs the simulator with zero operation latency; the HAL has
`--sim-nominal-latency` (`crates/chibio-hal/src/main.rs:59`), `script
test` has no such flag (`crates/chibioctl/src/scripttest.rs`). Add
`--latency`, and host tests over 48 h of simulated time for turbidostat and
chemostat, FP on and off, that check: no script failure, the stirrer never
on while pump 2 runs, no measurement during a pump-out, and the data
spacing. (Script-sleeps analysis §3 and §9, 2026-12-09.)

### CI: the turbidostat + zigzag run through the real processes
CI runs the control loop the user asked for (thermostat near target,
inoculate, turbidostat + zigzag, two zigzags) in-process on virtual time:
`ci_turbidostat_two_zigzags` in `crates/chibio-testkit/tests/scripts_cycle.rs`
(about 2 s). `scripts/ci/sim-smoke.sh` runs the real processes, but only with
the thermostat: the stack runs on the system clock, and calibration alone
takes over 5 minutes. Running the same zigzag check through the real
processes needs time acceleration for the whole stack (supervisor, HAL and
reactors on a shared `VirtualClock`). (CI session, 2026-12-10.)
