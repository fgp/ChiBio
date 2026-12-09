# Chi.Bio OS — backend changes for the new UI

Status: **draft for discussion.** These are the changes below the web layer
(runtime, scripting, standard scripts, contracts, RPCs) that the UI
redesign ([UI-REDESIGN.md](UI-REDESIGN.md)) needs. The HTTP layer itself
(`/api/v2`, the live stream) is described there; it only calls the RPCs
listed here.

Most items change shared contracts (`chibio-api`, docs/SCRIPTING.md,
docs/STATE.md, docs/RPC.md) and need the user's sign-off (CLAUDE.md).
"Decided" marks what the user already settled.

| ID | Change | Needed for (UI-REDESIGN.md) | Contract change |
|---|---|---|---|
| B1 | Active and inactive scripts | run phases, calibration, Start cycle (§3.4, §3.7a) | yes |
| B2 | OD calibration as a script | §3.7a | yes |
| B3 | Variable metadata additions | generated controls (§3.5 C8) | yes |
| B4 | Long-range history | charts with time ranges (§3.8 D2) | yes (RPC) |
| B5 | Script library and dry-run validation | Run setup (§3.4 R2, R3) | yes (RPC) |
| B6 | Event queries | Events page (§3.9 E2) | yes (RPC) |
| B7 | Experiment notes | §3.2 X6 | yes (RPC, schema) |

Related work in progress: script events (docs/EVENTS.md). B1 and B2 build
on it.

---

## B1. Active and inactive scripts (decided in principle, user 2026-12-09)

The attached scripts of a run stay fixed at the first start (D18), but each
one is **active** or **inactive**. Only active scripts run handlers and own
resources.

* **Run configuration:** `ScriptSpec` gains `active: bool` (active at the
  first start; default `true`, so existing configurations keep working).
  The standard preset (`RunConfig::standard`) attaches `thermostat`,
  `od_calibration` and `cycle`, **none active**: the user enables each
  controller (decided).
* **Ownership** is declared statically with `own([...])` as today, but held
  only while active. At the start, conflicts are checked among the scripts
  active at the start; at an **activation**, against the currently active
  scripts (`ResourceBusy` naming the owner). `manual` yields to an
  activating script, as at the start today.
* **Activation** (`ReactorControl::activate_script(name)`; only while the
  run is `Running`): take ownership, then schedule the script's timers as at
  a start: `every` handlers are due at once, `ev.first` is true on the first
  activation in the experiment. Its `state` and exports carry over from the
  last time it was active.
* **Activation check:** a script may declare `on(activate, "handler")`. The
  handler runs at each activation, before ownership is taken, with the
  script's and other scripts' variables readable and no hardware or
  measurement calls. If it throws, the activation is refused with
  `ControlError::Script` carrying the script's message, and nothing
  changes. The cycle uses it to refuse to run uncalibrated (B2).
* **Deactivation** (`ReactorControl::deactivate_script(name)`, or the script
  itself with a native `deactivate()`): like a stop for this script only:
  the stop flag ends a running handler (as `stop` does), pending one-shots
  are dropped, its resources are released and go safe, its `state` (last
  committed) and exports are kept. A self-deactivation takes effect when
  the current handler run completes (its `state` is committed first).
* **Status:** `ScriptState` gains `Inactive`; `ScriptStatus` reports it. A
  failed script is inactive and failed; activating it again clears the
  failure (as a stop/start does today).
* **Records:** events `script_activated` / `script_deactivated`
  `{script, by: "user" | "self" | "failure"}`.
* **Persistence:** the active set is part of the run checkpoint and is
  restored on resume (a resume re-activates exactly the scripts that were
  active, without running the activation check again).
* Variables of inactive scripts exist (declared at load); options remain
  writable, so the UI can set them before activating.
* Run stop / start: a stop deactivates everything (as today); a later start
  re-activates the scripts that were active at the stop. ⚠ Or start with
  none active again?
* Later, scripts might activate others (`activate("cycle")`); not needed
  now.
* Relation to script events (docs/EVENTS.md, being implemented): the
  activation check must be synchronous and able to refuse, so it is a
  handler kind of its own, not an event. Activation and deactivation could
  additionally be published as runtime events (`runtime.activated`,
  `<script>.deactivated`) for other scripts to react to; event queues of an
  inactive script are not delivered (⚠ dropped or kept until activation?).

Side effect: the light script and the custom programs can be attached at
the start and switched on during a run, as in the legacy UI (one of the
legacy adapter's gaps, docs/UI-ADAPTER.md).

Touches: `chibio-api` (`ScriptSpec`, `ScriptState`, `ReactorControl`,
events), the runtime (engine, timers, ownership, checkpoint `run`),
coordinator, RPC, docs/SCRIPTING.md §3/§4.3/§8, docs/STATE.md §5/§6.

## B2. OD calibration as a script (decided, user 2026-12-09)

Workflow: UI-REDESIGN.md §3.7a. Backend parts:

* **`scripts/std/od_calibration.rhai`** (new). Owns `stir`. Options:
  `true_od` (default 0), the settling parameters (EW factor, relative
  tolerance, `n_min`, interval, temperature tolerance and hold time),
  `stir_level`. Exports: `zero` (persisted), `calibrated` (bool,
  persisted), `status` (`waiting_temperature` / `measuring` / `settled`),
  progress values (readings, mean, standard error,
  slope, temperature deviation), `message`. The script alone decides when
  the readings have settled; it then stores the zero in its `state`,
  publishes it, records the result and deactivates itself (B1). There is
  no timeout and no giving up (decided, user 2026-12-09): it runs until it
  has settled or the user cancels it. A result at the `od.zero` clamp is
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
* **Recording the calibration** uses script events (docs/EVENTS.md, being
  implemented): the script `emit`s `od_calibration.settled`. A cancel is
  the user deactivating the script, so the script cannot report it itself;
  it shows as the runtime's `script_deactivated {by: "user"}` record (B1),
  and the previous zero and `calibrated` stay unchanged. Events carry no data (EVENTS.md E-7), so the
  values travel as usual: the exports (`zero`, `true_od`, the settled raw
  mean, `status`, `message`) and one `record(#{zero, raw, true_od})` sample
  at the end, so the values are in the data and the CSV. Assumption ⚠:
  emitted events are also written to the record stream (so the UI's event
  log and the calibration history, K5, can show them); EVENTS.md does not
  say so yet.
* **Persistence (decided):** within the experiment only. `zero` and
  `calibrated` are persisted exports and the script's `state` is
  checkpointed, so the calibration survives restarts and stop/start within
  the experiment. A new experiment starts uncalibrated.
* **Legacy:** the runtime's `od.zero`, `measure_od` and the API's one-shot
  `calibrate_od` stay for the legacy adapter until it is retired.
* ⚠ The legacy LEDF OD path (`LEDFa` = 0.673) is not implemented; drop it?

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
* `advanced` — kept out of the main controls (e.g. `cycle.light_until`).

The std scripts are annotated. Touches: `chibio-api::vars`, the store,
the script host's declaration parsing, docs/SCRIPTING.md §2.1.

## B4. Long-range history

The UI history (`ReactorControl::history`) holds ≤ 200 points in memory,
downsampled over the whole run. Charts with a time range (last hour, last
day, zoom) need:

* `history_range {names, from_t_exp, to_t_exp, max_points}`: downsampled
  points (min/max or mean per bucket) from the experiment database
  (`sample_values`), with clock corrections applied (STATE.md §6.3).
* ⚠ Where: the **reactor process** (it already has the database open and
  knows the segments) or a read-only reader in the supervisor / web service.
  Long read transactions must be avoided (WAL growth, STATE.md §2): read in
  bounded chunks.

## B5. Script library and dry-run validation

Run setup offers scripts and their initial values before anything is
attached:

* `ControlService::library()` (or per reactor): the scripts under
  `scripts/` with path, header description, and their declarations
  (exports/options with metadata, `own` list) — loaded with the script host
  without attaching them.
* `ReactorControl::validate_config(RunConfig)`: the checks of `configure`
  (load, declarations, initial values, ownership conflicts among the
  scripts active at the start) without storing anything.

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

## Order

1. B1 (everything in the calibration workflow depends on it).
2. B2 (with B1; the std run changes shape).
3. B3, B5 (Run setup and generated controls).

B7 is small and needed in the UI's phase 1 (U4); it can be done at any time.
4. B4, B6 (charts with ranges, events page).

The UI's first work packages (`/api/v2` stream, overview, system page) do
not wait for any of these.
