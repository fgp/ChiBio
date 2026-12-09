# Chi.Bio OS — backend changes for the new UI

Status: **agreed** (user, 2026-12-09): the design decisions below and the
contract changes of B1–B7 are signed off. These are the changes below the web layer
(runtime, scripting, standard scripts, contracts, RPCs) that the UI
redesign ([UI-REDESIGN.md](UI-REDESIGN.md)) needs. The HTTP layer itself
(`/api/v2`, the live stream) is described there; it only calls the RPCs
listed here.

Most items change shared contracts (`chibio-api`, docs/SCRIPTING.md,
docs/STATE.md, docs/RPC.md); the user signed them off on 2026-12-09
(CLAUDE.md). "Decided" marks individual decisions.

| ID | Change | Needed for (UI-REDESIGN.md) | Contract change |
|---|---|---|---|
| B1 | Reactors join experiments; controllers switched individually (no run start/stop) | phases, calibration, Start cycle (§3.4, §3.7a, §4) | yes |
| B2 | OD calibration as a script | §3.7a | yes |
| B3 | Variable metadata additions (**done**) | generated controls (§3.5 C8) | yes |
| B4 | Long-range history | charts with time ranges (§3.8 D2) | yes (shared read code, `ExperimentInfo` path; no RPC) |
| B5 | Script library and dry-run validation (**done**) | reactor setup (§3.4 R2, R3) | yes (RPC) |
| B6 | Event queries | Events page (§3.9 E2) | yes (RPC) |
| B7 | Experiment notes | §3.2 X6 | yes (RPC, schema) |
| B8 | Manual control lives only while a client is connected | manual control (§3.6), safety | yes (RPC) |
| B9 | Full variable history, independent of storage | charts | yes (RPC) |

Script events (docs/EVENTS.md) are implemented on `rust`; B1 and B2 build
on them.

---

## B1. Reactors join experiments; controllers are switched individually (decided, user 2026-12-09)

**There is no run start/stop any more.** A reactor is **added** to the
current experiment, once; from then on its scripts (the *controllers*) are
switched on and off one by one. Only active scripts run handlers and own
resources.

### B1.1 Adding a reactor to the experiment

* `ReactorControl::join(RunConfig)` (forwarded by the API as "add reactor
  to experiment") replaces `configure` + the first `start`: it validates and
  snapshots the scripts (D18), writes the `devices` row (join), the run
  configuration, a `joined` event and the first checkpoint in one
  transaction, as the first start does today. Needs a current experiment
  (`NoExperiment`), the device Ready, and a trusted clock
  (`ClockUnconfirmed`, as for the first start today). A reactor joins at
  most once per experiment; the scripts are fixed from then on.
* All scripts are **inactive** after the join. `t_exp` starts at the join
  and runs continuously until the experiment ends.
* There is **no leaving** before the experiment ends; `end_experiment`
  deactivates every controller, writes the final checkpoint and releases the
  reactor (as `leave_experiment` today).
* Not joined: manual control only (as `Idle` outside an experiment today).
* **No initial values** (decided, user 2026-12-09):
  `RunConfig.initial_values` is removed. Options and writable exports are
  set while a script is inactive, before switching the controller on; the
  run configuration is only the list of scripts.

### B1.2 Active and inactive scripts

* **Ownership** is declared statically with `own([...])` as today, but held
  only while active. An **activation** is checked against the currently
  active scripts (`ResourceBusy` naming the owner); `manual` yields to an
  activating script, as at the start today. While no controller owns a
  resource, manual control works (filling, cleaning; UI-REDESIGN.md H1a).
* **Activation** (`ReactorControl::activate_script(name)`; only while
  joined and not paused): take ownership, then schedule the script's timers
  as a start does today: `every` handlers are due at once, `ev.first` is
  true on the first activation in the experiment. Its `state` and exports
  carry over from the last time it was active.
* **Activation check:** a script may declare `on(activate, "handler")`. The
  handler runs at each activation, before ownership is taken, with the
  script's and other scripts' variables readable and no hardware or
  measurement calls. If it throws, the activation is refused with
  `ControlError::Script` carrying the script's message, and nothing
  changes. The cycle uses it to refuse to run uncalibrated (B2).
* **Deactivation** (`ReactorControl::deactivate_script(name)`, or the script
  itself with a native `deactivate()`): the stop flag ends a running handler
  (as `stop` does today), pending one-shots are dropped, its resources are
  released and go safe, its `state` (last committed) and exports are kept.
  A self-deactivation takes effect when the current handler run completes
  (its `state` is committed first).
* **All off:** `ReactorControl::deactivate_all()` on the urgent lane (the
  "stop" button of the UI for one reactor: every controller off, outputs
  safe). Not a lifecycle change: the reactor stays in the experiment.
* **Deactivation works in every state** (review B-S2): `deactivate_script`
  and `deactivate_all` are accepted in every state of a joined reactor,
  including `Paused` and `WaitingForReactor`. They change the active set
  (and the checkpoint, below) even when nothing can be released at the HAL
  at that moment. The reply means ownership is released; the outputs are
  off at the latest when the lease expires (30 s). A paused reactor resumes
  only the scripts still active.
* **Status:** `ScriptState` gains `Inactive`; `ScriptStatus` reports it. A
  failed script is inactive and failed; activating it again clears the
  failure.
* **Records:** events `script_activated` / `script_deactivated`
  `{script, by: "user" | "self" | "failure" | "experiment_end"}`.
* **Persistence:** the active set is part of the checkpoint and is restored
  on resume (a resume re-activates exactly the scripts that were active,
  without running the activation check again). Changes of the active set
  go into the checkpoint on the normal interval; no extra checkpoint
  (decided, user 2026-12-09, rejecting review B-S1). The split between
  transactions (committed often, surviving a process crash) and durable
  checkpoints (written to disk rarely, for a full controller reboot, where
  falling back up to 15 min is acceptable) is to be revisited separately.
* Variables of inactive scripts exist (declared at the join); options and
  writable exports remain writable.
* **Script memory: `persist` and `state`** (decided, user 2026-12-09).
  A script has two private maps, both declared at the top level by their
  defaults and both checkpointed and restored on resume:
  * `persist.x = default;` keeps its value for the whole experiment,
    across deactivation and re-activation (today's `state`: controller
    integrals, histories, counters).
  * `state.x = default;` is set back to its defaults whenever the script is
    deactivated (by the user, itself, failure, `deactivate_all` or the
    experiment end, in every reactor state): per-activation bookkeeping,
    e.g. in `cycle` `start_t`, `cycle_ended`, `mixed_since`,
    `delay_warned`, `started`, `dt_ok`, `ev_dt`, `ev_dt_reliable`.
  The rules of SCRIPTING.md §6 (declaration, types, transactions) apply to
  both. Existing std scripts move their long-lived fields to `persist`.
* **Exports with `persist: false`** (the existing meta key, default
  `true`): not saved in checkpoints, and set back to their default when the
  script is deactivated (and on resume). The change is recorded like any
  other write, so the UI sees it at once. Uses: status and progress
  exports (`thermostat.thermalized`, `od_calibration.status` and its
  progress values). Exports with `persist: true` keep their values across
  deactivation.
* Later, scripts might activate others (`activate("cycle")`); not needed
  now.
* Relation to script events (docs/EVENTS.md): the
  activation check must be synchronous and able to refuse, so it is a
  handler kind of its own, not an event. Activation and deactivation could
  additionally be published as runtime events for other scripts to react
  to. Events for an inactive script are **dropped** (decided, user
  2026-12-09): a freshly activated script never sees stale events.

### B1.3 What changes in the lifecycle

| Today | New |
|---|---|
| `RunState::Idle` / `Running` / `Stopping` | **not joined** / **joined** (no stopping: deactivation is per script and quick) |
| `Paused { reason }` (device faulted / absent, HAL down) | unchanged, for a joined reactor: active scripts are paused, resume by themselves |
| `WaitingForReactor { resume_pending }` | unchanged |
| `configure`, `start`, `stop` | `join(RunConfig)`, `activate_script`, `deactivate_script`, `deactivate_all` |
| segments at every start/stop and resume | segments only at resumes (process / device restarts) |
| checkpoint `lifecycle: running/idle` | joined + the active set |
| `start` / `stop {reason}` events | `joined`; `script_activated` / `script_deactivated` |
| samples "while a run is active" | samples after every handler run of an active script (and manual measurements of a joined reactor) |
| `ev.first` = first run in the experiment | unchanged (first activation in the experiment) |

Side effects: the light script and the custom programs are attached at the
join and switched on during the experiment as needed (as the legacy UI
could).

**Recording without controllers** (decided, user 2026-12-09): nothing
extra. Samples are written after handler runs of active scripts (and for
manual measurements), so a joined reactor with no controller on records
only manual measurements; the runtime does not log the sensors on its own.

Touches: `chibio-api` (`ReactorControl`, `RunState`, `RunConfig`,
`ScriptState`, events), the runtime (engine, timers, ownership),
coordinator (lifecycle, checkpoints, segments, resume), storage (events,
checkpoint `run`), RPC, `chibioctl` (`start`/`stop` → `join`,
`activate`/`deactivate`), the full-stack and soak tools, docs/SCRIPTING.md
§3/§4.3/§8, docs/STATE.md §4–§9, §12.

## B2. OD calibration as a script (decided, user 2026-12-09)

Workflow: UI-REDESIGN.md §3.7a. Backend parts:

* **`scripts/std/od_calibration.rhai`** (new). Owns `stir`. Options:
  `true_od` (default 0), the settling parameters (EW factor, relative
  tolerance, `n_min`, interval), `stir_level`. **Temperature:** the
  calibration does not read temperatures itself. It polls
  `thermostat.thermalized` and starts measuring once it is true (decided,
  user 2026-12-09). The thermostat must be active during a calibration; if
  it is not, the wait does not finish and the user cancels (no UI logic
  for this, rejecting review B-S3).
* **`thermostat.thermalized`** (new read-only export of the thermostat,
  bool): true once the IR temperature has been within a tolerance of
  `thermostat.target` for a hold time (thermostat options, e.g. 0.5 °C and
  5 min); false after a target change, on a blind run (no usable reading)
  or when the temperature leaves the tolerance. Declared with
  `persist: false`, so it is false while the thermostat is inactive.
* `od_calibration` exports: `zero` (persisted), `calibrated` (bool,
  persisted), `status` (`idle` / `waiting_temperature` / `measuring`; it is
  `persist: false`, so it is `idle` again once the script has deactivated
  itself: a finished calibration shows in `calibrated` / `calibrated_at`),
  progress values (readings, mean, standard error,
  slope), `message`. The script alone decides when
  the readings have settled; it then stores the zero in its `state`,
  publishes it, records the result and deactivates itself (B1). There is
  no timeout and no giving up (decided, user 2026-12-09): it runs until it
  has settled or the user cancels it. A zero outside the plausible range (legacy limits 0 … 100 000) is
  not accepted; the script keeps measuring and says so in `message`
  (`log_warn` → alert).
  Algorithm as pure functions (EW mean/variance/slope, settling test,
  inverse OD formula), tested like the other std scripts.
* **Native `measure_od_raw(n)`**: the `measure_od` protocol, returning the
  mean raw laser reading (and setting `od.raw`), without applying
  `od.zero`. Used by `od_calibration` and `cycle`.
* **`cycle` changes:** converts its raw readings to OD with
  `od_calibration.zero` and `od.cal_a`/`od.cal_b` (legacy formula); an
  activation check that refuses activation unless
  `od_calibration.calibrated` (message: "OD not calibrated in this
  experiment: run the calibration first"); no `enabled` option (activation
  replaces it).
* **Recording the calibration.** At the end the script writes one
  `record(#{zero, raw, true_od})` row (source `od_calibration`), so the
  values are in the data and the CSV, and the UI's calibration display and
  history (K2, K5) read them from there. It also `emit`s
  `od_calibration.settled` for other scripts (docs/EVENTS.md; events carry
  no data). Emitted events are **not** written to the record stream (as
  implemented); the calibration does not need them there. A cancel is the
  user deactivating the script; it shows as the runtime's
  `script_deactivated {by: "user"}` record (B1), and the previous zero and
  `calibrated` stay unchanged.
* **Persistence (decided):** within the experiment only. `zero` and
  `calibrated` are persisted exports and the script's `state` is
  checkpointed, so the calibration survives restarts and stop/start within
  the experiment. A new experiment starts uncalibrated.
* **The old calibration is removed** (decided, user 2026-12-09): the
  runtime's `od.zero`, `measure_od` (replaced by `measure_od_raw`), the
  `calibrate_od` action and RPC, its API endpoint and the `od_calibrated`
  runtime event. `od.cal_a` / `od.cal_b` stay (the curve constants the
  cycle uses).
* The legacy LEDF OD path (`LEDFa` = 0.673) is dropped for now (decided,
  user 2026-12-09).

Touches: `scripts/std/`, the runtime's natives (`measure`), the std-script
tests and vectors, docs/SCRIPTING.md §5/§11.

## B3. Variable metadata additions

`VarMeta` and the Rhai `export`/`option` meta map gain optional fields so the
UI can generate controls:

* `label` — short display name ("OD target"); falls back to the name.
* `choices` — allowed values for strings/ints (`cycle.mode`:
  `turbidostat | chemostat | off`; `fpN_led`; bands). **Validated** by the
  store (an invalid value is rejected at write time).
* `group` — grouping within a script's panel ("Pumps", "FP 1").
* `step` / `precision` — numeric input step and display precision.
* `advanced` — kept out of the main controls (internal values such as counters).

The std scripts are annotated. Touches: `chibio-api::vars`, the store,
the script host's declaration parsing, docs/SCRIPTING.md §2.1.

*Implemented* (all of the above, `step`/`precision` included): `VarMeta` has
`label`, `group`, `advanced`, `choices`, `step`, `precision`; `choices` (strings
and ints) are enforced on every write and on the declared default; every
option and export of the std scripts has a `label` and `group`, and every
string option has `choices` (`cycle.mode`, `fpN_led`, `fpN_*_band`,
`light.led`, `od_calibration.status`). Validation errors read as sentences
(`OutOfRange` has a `unit`; "must be between 6 and 3600 s"). Scripts also
declare `describe(#{title, description, standard})` and `needs([...])` for B5.
RPC.md §8c, SCRIPTING.md §2.1–§2.2.

## B4. Long-range history

The UI history (`ReactorControl::history`) holds ≤ 200 points in memory,
downsampled over the whole run. Charts with a time range (last hour, last
day, zoom) need:

* `history_range {names, from_t_exp, to_t_exp, max_points}`: downsampled
  points (min/max or mean per bucket) from the experiment database
  (`sample_values`), with clock corrections applied (STATE.md §6.3).
* **Not in the reactor process** (decided, user 2026-12-09): a long query
  must never block it. **`chibio-web` reads the experiment database
  itself, read-only** (decided, user 2026-12-09), on its blocking thread pool, with the path
  from the supervisor's `ExperimentInfo` (no path building). It reads in
  bounded chunks with short transactions (WAL growth, STATE.md §2) and
  applies the clock corrections from the `segments` table, with the same
  read code as the CSV export (`chibio-control::storage`, shared, not
  copied). This relaxes the rule that the web service only talks RPC: it
  may also open experiment databases read-only (docs/ARCHITECTURE notes and
  REFACTORING.md G1 to be updated).
* **Reader rules** (review): a reader must never hold up the writers or
  let the WAL grow:
  * each chunk is materialised and its read transaction ended before the
    next; never stream an HTTP response from an open cursor; a time limit
    per statement;
  * the supervisor's durability tick alerts when the WAL exceeds a size
    (e.g. 64 MB); `wal_checkpoint(TRUNCATE)` at `end_experiment` and
    shutdown tolerates and retries a busy result;
  * the reader needs write access to the experiment folder for the `-shm`
    file (everything runs as root today), and checks `user_version`,
    refusing a newer schema cleanly;
  * the database lags the reactor by up to 60 s (flush interval): charts
    join the range with the live stream by `seq`;
  * `from_t_exp` / `to_t_exp` are corrected times; each point carries the
    tentative/unresolved flag of its segment (UI-REDESIGN D5);
  * range lookups use an index on `(dev, t_exp)` (added with the B7
    migration) or a binary search on `(dev, seq)`;
  * the shared read code lives in a small crate (e.g. `chibio-store-read`)
    so `chibio-web` does not link the control runtime.
  There is no RPC for B4.

  *Implemented* as `chibio_store_read::history_range(db_path, device, names,
  from_t_exp, to_t_exp, max_points)`: a `device` argument was added (each
  device has its own `t_exp` axis), a point carries `tentative` and
  `unresolved`, the result carries `db_last_seq` for the join with the live
  stream, and `ExperimentInfo.db_path` is the supervisor's path of the
  database. STATE.md §14 has the reader rules as implemented.

## B5. Script library and dry-run validation

The setup of a reactor (which scripts to attach when it joins) offers the
library's scripts before anything is attached:

* `ControlService::library()` (or per reactor): the scripts under
  `scripts/` with path, header description, and their declarations
  (exports/options with metadata, `own` list) — loaded with the script host
  without attaching them.
* `ReactorControl::validate_config(RunConfig)`: the checks of `join` (load,
  declarations, script names) without joining. Ownership conflicts are no
  longer a configuration error: they are checked at each activation (B1).

*Implemented* as `ReactorControl::library()` and `validate_config` on the
reactor service (the reactor owns the script directory and the script host):
`LibraryScript {name, path, title, description, standard, needs, owns,
options, exports, error}` and `ConfigCheck {errors, warnings}` of
`ConfigIssue {script, message}`. `join` runs the same checks and refuses
errors. Beyond "load, declarations, names" it checks `needs([...])`
(declared by the scripts; replaces the hard-coded "cycle needs od_calibration"
of `join`) as errors, and resources owned by two scripts as warnings (the web
setup page's `light`/`c1` and UV checks, generically). docs/SCRIPTING.md §2.2,
RPC.md §8c.

## B6. Event queries

`records` pages through everything; an events page needs only events:
`records` gains an optional filter (`kinds`, `events`, `sources`) and a
backward direction (`before_seq`) for "the newest N events".

## B7. Experiment notes (first version, user 2026-12-09)

* A free-text `notes` column in the `experiment` table (schema migration;
  the supervisor owns that row, STATE.md §2), limited to e.g. 64 KiB.
* `ControlService::set_experiment_notes(folder | current, text)`; the notes
  are part of `ExperimentInfo`. Editable while the experiment is current and
  after it ended.
* The CSV export writes them next to the data files (`export/notes.txt`), so
  they travel with the data.

---

## B8. Manual control lives only while a client is connected (decided, user 2026-12-09)

**Status: implemented** on `rust-wp-ui-manual` (reactor, RPC, `chibioctl`;
the session per stream connection and the keep-alive in `chibio-web` are the
web session's). Decisions made in the implementation:

* The session id is **chosen by the client** (`ManualSession`, 1-64 of
  `[0-9A-Za-z_-]`, e.g. a UUID without braces); the first `manual_set` creates
  the session, so there is no `manual_session_open` call and nothing to leak.
  `manual_keepalive` of an unknown or expired session is not an error: it
  returns the resources the session holds (empty), which is how a client
  notices that it lost them (expiry, a script took one over, restart).
* **No timed manual runs and no duration parameter:** manual outputs are
  plain on/off/value; a dead client is handled by session expiry.
* `manual_session_ttl` is `CoordinatorConfig::manual_session_ttl` (default
  10 s), no command-line flag.
* Owner strings: `manual:<session>`; the `ResourceBusy` owner names the
  holder (`script:<name>` or `manual:<session>`).
* `chibioctl reactor <dev> set <raw var> <value> [--hold] [--session ID]`
  opens a session (random `ctl-...` id unless `--session`); `--hold` renews
  it every 3 s until Ctrl-C / SIGTERM, then releases. Without `--hold` the
  value lasts about one TTL. `chibioctl reactor <dev> release <session> <res>`.
* Urgent lane: `release_manual` and `manual_keepalive` are never dropped for
  a passed RPC deadline (`Run::Always`); `manual_set` is `Run::Mutate`.


Manual control (raw outputs set by a person: pumps, stirrer, LEDs, heater)
must not outlive the person watching it. Today `manual` always counts as
alive, so the adapters renew its HAL lease for ever, and a browser that
crashes during a manual pump run leaves the pump running.

* **Manual sessions.** Manual ownership belongs to a *manual session*
  (`ManualSession`, an opaque id), not to one shared `manual` owner.
  `chibio-web` creates one per live-stream (SSE) connection, i.e. per open
  page, and tells the page its id; a reload is a new connection and a new
  session. `chibioctl` creates one for the duration of a command.
* **API.** `ReactorControl::manual_set(session, name, value)` replaces
  `set_variable` on raw variables (`set_variable` on a raw variable is
  rejected with a pointer to `manual_set`); `release_manual(session,
  resource)`; `manual_keepalive(session)` renews every resource of that
  session. Ownership rules as today: a script owning the resource →
  `ResourceBusy`. A resource held by **another** manual session →
  `ResourceBusy` naming it as well (sessions do not take over each other's
  pumps); the holder releases, or its session expires.
* **Liveness.** A session is alive while it is renewed: `chibio-web` calls
  `manual_keepalive` every few seconds for each open stream connection
  (server-side, so background-tab timer throttling does not matter), and
  stops when the connection closes. After `manual_session_ttl` (default
  10 s) without renewal, the reactor releases all resources of the session:
  ownership ends, outputs go safe through the adapters (and the HAL lease
  expires anyway if the reactor itself is gone). Record:
  `manual_released {session, resources, by: "user" | "expired"}`.
* **Consequences (accepted):** manual settings end when the page is closed
  or reloaded, the network drops for longer than the TTL, or the
  `chibioctl` command ends (`chibioctl` gets a `--hold` mode that keeps the
  session alive until Ctrl-C). Timed manual doses stay browser-timed; after
  a crash a pump runs at most the TTL too long. A HAL-timed manual run can
  be added later if exact manual doses are needed.
* **Not persisted.** Manual sessions are not checkpointed; a reactor
  restart ends them all (as today's manual ownership is not restored).

Touches: `chibio-api` (`ReactorControl`, `Owner`, events), the coordinator
and adapters (ownership, liveness), RPC, `chibioctl`; `chibio-web` (session
per stream connection, keep-alive) is the web session's.

## B9. Full variable history, independent of storage (decided, user 2026-12-09)

**Status: implemented** on `rust-wp-ui-history` (backend, RPC, `chibioctl`;
route, stream consumer and charts in `chibio-web` are the web session's).
Shapes: RPC.md §8d. The ended-experiment case lives in the supervisor
(`ControlService::experiment_history`, which also forwards to a running
reactor), so the web service makes one call. Live updates are
`ReactorControl::variable_updates` (polled, since the reactor has no push
channel); `chibio-web` turns batches into the stream event. `history_range`
stays in `chibio-store-read` but only `chibio-control::storage::history` uses
it. The old `history(since_t_exp, names)` call and its DTOs were replaced.

The UI plots the history of exported variables. It must not know how or
where that history is stored: it neither reads the database (B4's
`history_range` on the DB file) nor fills the not-yet-committed tail from
raw `sample` records in the live stream. The backend serves **the full
history**, committed or not.

* **One history call** (reactor control API, RPC and an HTTP route of the
  web server): `history {names, from_t_exp, to_t_exp, max_points}` returns
  downsampled series (min/max/mean per bucket, as in B4) covering
  everything up to *now*, including values not yet committed to the
  database. How the backend merges the database and its in-memory tail is
  its own business. For ended experiments (no reactor attached), the same
  call is answered from the database alone.
* **Live values, not records:** the live stream carries updates of
  exported variables (`{t_exp, name, value}` batches), which the UI
  appends to its series. The UI no longer subscribes to raw `sample`
  records.
* B4's `chibio_store_read::history_range` becomes an implementation detail
  of the backend; `chibio-web` stops calling it directly.

Touches: the reactor (history over DB plus uncommitted tail), `chibio-api`
(`ReactorControl`, stream event), RPC; `chibio-web` (route, stream
consumer, charts) is the web session's.

## Order

1. B1 (everything in the calibration workflow depends on it; the largest
   change: the coordinator's lifecycle).
2. B2 (with B1; the std run changes shape).
3. B3, B5 (reactor setup and generated controls).

B7 is small and needed in the UI's phase 1 (U4); it can be done at any time.
B8 before any device test of the new UI.
4. B4, B6 (charts with ranges, events page).

The UI's first work packages (`/api/v2` stream, overview, system page) do
not wait for any of these.
