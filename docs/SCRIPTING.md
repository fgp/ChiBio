# Chi.Bio OS — Scripting guide (WP 1.2)

Control loops on Chi.Bio OS are **Rhai scripts** attached to a reactor. This
document is the user-facing API; WP 3.1 implements it and WP 3.3 writes the
standard library against it. Plan: REFACTORING.md §5.4.1–§5.4.6, §5.4.10.
Rhai itself is documented at <https://rhai.rs/book/>; the engine is pinned to
rhai 1.27 with the `sync` feature.

---

## 1. Scripts at a glance

* A script is one `.rhai` file. Its **name** is the file stem, e.g.
  `thermostat` for `thermostat.rhai`: `[a-z][a-z0-9_]{0,31}`, not a reserved
  namespace (§4.1).
* A reactor **joins** an experiment with several scripts (the standard
  set: `std/thermostat.rhai` + `std/cycle.rhai`). Library scripts live in
  `scripts/` (`scripts/std/…`, `scripts/std/custom/…`). At the join the
  attached sources are **snapshotted** into the experiment; later edits to
  the library have no effect until the next experiment. After the join every
  script is **inactive**; the user **activates** and deactivates them one by
  one (§8). An inactive script has its variables (options and exports are
  writable) but runs nothing and owns nothing.
* A script has two parts:
  * the **top level** — declarations only, run when the script is loaded
    (and again on every restart);
  * **functions** — handlers that run on events, and helpers.
* Each script runs on its own thread. Handlers of one script never run
  concurrently; different scripts run in parallel.

```rhai
// thermostat.rhai (excerpt)
export("target", #{ unit: "°C", min: 0.0, max: 50.0, default: 37.0,
                    writable: true, record: true, role: "temperature_setpoint" });
own(["heater"]);
on(every(30.0), "handle_tick");

persist.integral = 0.0;        // field kept for the experiment, declared by its default
const GAIN_P = 0.25;

fn handle_tick(ev) {
    let e = thermostat.target - temp.ir;   // device variables are read directly
    heater.duty = clamp(GAIN_P * e + persist.integral, 0.0, 1.0);
}
```

---

## 2. The top level (declarations)

Allowed at the top level, and nowhere else (except `on(after(..))`, §3.3):

| Statement | Meaning |
|---|---|
| `export(name, meta)` | declare an exported variable `<script>.<name>` |
| `option(name, meta)` | declare a user option `<script>.<name>` |
| `own([ns, ...])` | own raw resource namespaces (§4.3); may be called several times |
| `needs([name, ...])` | scripts that must be attached with this one (checked by `validate_config` and `join`, §2.2); may be called several times |
| `describe(#{ title, description, standard })` | what the script is, for the script library (§2.2); all keys optional; at most once is meaningful (later calls overwrite the given keys) |
| `on(event, "handler")` | register a handler for an event (§3) |
| `const NAME = value;` | constants (visible in functions as `global::NAME`, or directly in top-level code) |
| `state.field = default;` | declare a persistent field with its default (§6) |
| `fn name(...) { ... }` | function definitions |

Rules (violations are load errors, shown in the UI and as `ControlError::Script`):
* **No `let` at the top level.** Values there would silently not persist. Use
  `persist.x = …`, `state.x = …` or `const`.
* **No hardware or measurement calls at the top level.**
  `measure_*`, `read_temperatures`, `record` and writes to device variables
  are not available while loading.
* Reading device variables at the top level is allowed but discouraged (they
  may not have values yet).
* Every handler named in `on(..)` must exist and take exactly one parameter
  (`ev`).
* `on(activate, "handler")` (at most once, top level only) declares the
  **activation check** (§8).
* Declared names must be identifiers (`[a-z][a-z0-9_]{0,31}`) and unique
  within the script.

### 2.1 `export(name, meta)` and `option(name, meta)`

`meta` is a map. Keys:

| Key | Type | Default | Notes |
|---|---|---|---|
| `default` | float / int / bool / string | **required** | also fixes the variable's type |
| `unit` | string | `""` | display only |
| `min`, `max` | number | none | numeric types only; inclusive |
| `writable` | bool | export: `false`; option: always `true` | writable through the API / UI |
| `record` | bool | `false` | included in sample records (data, CSV, UI history) |
| `persist` | bool | `true` | saved in checkpoints, restored on resume |
| `role` | string | none | `"temperature_setpoint"`: min/max are clamped to the HAL's safety cap (0–35 °C in the test profile, 0–50 °C in production); writes above the cap are rejected everywhere |
| `description` | string | none | shown in the UI |
| `label` | string | none | short display name ("OD target"); the UI falls back to the variable's name |
| `group` | string | none | grouping within the script's panel ("Pumps", "FP 1") |
| `advanced` | bool | `false` | kept out of the main controls (internal values such as counters) |
| `choices` | array of strings or ints | none | the allowed values (type: string or int, the same as `default`, not empty, `default` must be one). **Enforced** on every write (script, API, checkpoint restore), with *"cycle.mode must be one of: turbidostat, chemostat, off"*; the UI shows a selector |
| `step` | number | none | step of a numeric input (numbers only, > 0) |
| `precision` | int 0..9 | none | decimals shown for a number (numbers only) |

* **Exports** are outputs of the script (e.g. `cycle.od`) or user-settable
  targets (e.g. `thermostat.target` with `writable: true`). The script may
  write its exports; the API may write them only if `writable`.
* **Options** are user parameters (e.g. `cycle.mode`). The API can always
  write them; **the script cannot** (writing one is an error).
* Initial values: the default, or on resume the persisted value. There are
  no per-run initial values: options are set (through the API) while the
  script is inactive, before it is activated.
* An export with `persist: false` (status and progress values) is **not**
  checkpointed and goes back to its default whenever the script is
  deactivated (in every reactor state, whatever the cause) and on resume.
  The reset is an ordinary write: it is recorded and visible at once.
  Exports with `persist: true` keep their value across deactivation.
* The presentation keys (`label`, `group`, `advanced`, `choices`, `step`,
  `precision`) have no effect on the runtime besides `choices`; they are part
  of `VarMeta` (JSON: `label`, `group`, `advanced` (omitted when false),
  `choices` (omitted when empty), `step`, `precision`) so the UI can generate
  its controls, labels and groups from the declaration alone. The standard
  scripts declare all of them for every option and export.

### 2.2 `describe`, `needs` and the script library

* `describe(#{ title: "Cycle", description: "...", standard: true })`: the
  display title (default: the script's name), a sentence about the script,
  and whether it belongs to the standard set that a new reactor preselects.
* `needs(["od_calibration"])`: the scripts that must be attached together
  with this one. A configuration without one is an **error** of
  `ReactorControl::validate_config` and refuses `join`. Needs are not
  transitive-checked beyond what each script declares; they do not order
  anything. A script and one it needs may own the same resource (they take
  turns by design: `od_calibration` and `cycle` share `stir`).
* **The library** (`ReactorControl::library`): every `*.rhai` file under the
  reactor's script directory (up to three levels deep, hidden files
  skipped), loaded alone without side effects. A script's name is its
  file's stem (`std/custom/c1.rhai` is `c1`). Each entry carries `path`,
  `title`, `description`, `standard`, `needs`, `owns`, and `options` and
  `exports` with their full `VarMeta`; a file that does not load is listed
  with `error` set. Standard scripts come first (in the order of
  `RunConfig::standard()`), then the rest by path.
* **`validate_config(RunConfig)`**, and the same checks inside `join`:
  * *errors* (a join is refused): no scripts; a name used twice; a script
    that cannot be read or does not load (syntax, top-level rules, invalid
    name, a library path that is absolute or has `..`); a `needs` entry that
    is not in the set;
  * *warnings*: two or more scripts own the same resource (e.g. `light` and
    `c1` both own `led_d` / `led_f`; `c2` to `c6` all own `uv`): only one of
    them can be switched on at a time, which the activation check enforces
    (`ResourceBusy`). A script and one it `needs` are not reported (the OD
    calibration and the cycle share the stirrer).
  Problems are returned as `{errors: [{script, message}], warnings: [...]}`
  with ready-to-display messages; every problem is listed, not just the first.
  `join` returns the first load error as `ControlError::Script`, other
  errors as `InvalidArgument` (messages joined by "; ").

---

## 3. Events

### 3.1 Declaring handlers
```rhai
on(every(60.0), "handle_cycle_start");  // repeating, period in seconds (≥ 1.0)
on(after(10.0), "handle_warmed_up");    // one-shot, delay in seconds (≥ 0) from the run start
on(event("cycle.measured"), "handle_measured");  // a named event of a script (§3.6)
```
**Naming convention:** a handler is named `handle_<event>`, after what has
happened when it runs (`handle_tick`, `handle_settled`,
`handle_pumped_out`), so handlers stand out from helper functions. The
runtime does not enforce it; the standard library follows it.
Event types: time (`every`, `after`) and named script events (`event`,
§3.6). Later ones (variable changes, runtime events, HAL completions;
docs/EVENTS.md) will use the same `on(<event>, "<handler>")` form.

### 3.2 Timing rules
* Time is **experiment time** `t_exp` (seconds; docs/STATE.md §4).
* `every(p)`: the first run is **due immediately** when the script is
  activated (legacy: the cycle and the thermostat start at once); afterwards
  due at `t0 + k·p`. After a re-activation `ev.dt` covers the inactive time,
  `ev.missed` is 0 and `ev.first` is true only if the handler never ran in
  this experiment. Events sent to an inactive script are dropped.
* **Missed runs run once** (D19). If a handler is due while the script is
  busy (another handler, a long measurement), or the process was down, it runs once when
  possible; `ev.missed` says how many due times were skipped; the next due
  time stays on the `t0 + k·p` grid (the next grid point after now).
* Due events of one script are run in due-time order (ties: declaration
  order).
* Timers persist across restarts (in experiment time), so after a resume
  `ev.dt` includes the downtime when the clock is trusted (§5.5).

### 3.3 `after` inside handlers
`on(after(d), "handler")` may also be called **inside a handler** to
schedule a one-shot `d` seconds from now. Pending one-shots persist like
timers. `on(every(..))` is top-level only.

There is **no `sleep`**. A step that must wait (let the liquid settle, keep
the stirrer off while a pump runs) ends the handler and continues in the
handler of a one-shot; data for the next step goes into `state`
(continuation style):
```rhai
fn handle_cycle_start(ev) { stir.level = 0.0; on(after(5.0), "handle_settled"); }
fn handle_settled(ev)     { cycle.od = od_of_readings(measure_od_readings(4)); stir.level = 0.5; }
```

### 3.4 A run's effects apply when it returns
A handler run is a transaction. Its **effects** — writes to device variables
(§4), `state` changes (§6), `on(after(..))` one-shots and `record()` rows —
take effect **together when the handler returns normally**. A run that ends
with an error (a throw, a failed measurement, a deadline, a stop) has **no
effects**. Only `log*` messages are written at once.
* Within the run, reading a variable it has written returns the new value.
* Writes are checked at the call (§4.5), so errors point at their line;
  the values reach the store (and the hardware) only at the end, all in one
  step: several outputs change together.
* Consequence: **measurements first, effects last.** A write followed by a
  measurement in the same handler takes effect *after* the measurement
  (`stir.level = 0.0; measure_od_raw(4)` measures while stirring). The runtime
  logs a warning when a handler with pending writes or one-shots makes a
  blocking call (`measure_*`, `read_temperatures`). Split the handler there.
* Something that must happen even if a step fails is handled with
  `try`/`catch` and a normal return (e.g. the cycle stops its pumps when a
  measurement fails), not by writing and then throwing.

### 3.5 The event argument `ev`
| Field | Type | Meaning |
|---|---|---|
| `ev.handler` | string | the handler's name |
| `ev.now` | float | experiment time at the start of this run (s) |
| `ev.scheduled` | float | the due time this run was scheduled for (s) |
| `ev.dt` | float | seconds since this handler's previous run started (0.0 on its first run); includes downtime |
| `ev.missed` | int | due times skipped since the previous run |
| `ev.first` | bool | first run of this handler in this experiment (not after a resume) |
| `ev.dt_reliable` | bool | `false` only on the first run after a resume made while the clock was unconfirmed: `dt` then assumes the downtime was 0 |

Use `ev.dt` and `ev.missed` to handle gaps, e.g. skip a growth-rate update
when `ev.dt > 3.0 * period` or `!ev.dt_reliable`.

For a named event (§3.6) `ev` has `handler`, `now`, and instead of the timer
fields: `ev.event` (the full name, e.g. `"cycle.measured"`), `ev.source`
(the emitting script) and `ev.time` (when it occurred, s; `ev.now − ev.time`
is the delivery delay, e.g. after a restart).

### 3.6 Named events between scripts
Scripts tell each other what happened with named events (docs/EVENTS.md).
Events carry **no data**: a subscriber reads what it needs from exported
variables when its handler runs.
```rhai
// in cycle.rhai (handlers only)
emit("measured");                    // the event "cycle.measured", now
emit_after(5.0, "settled");          // "cycle.settled", 5 s from now
// in light.rhai (top level)
on(event("cycle.measured"), "handle_measured");
```
* `emit(name)`, `emit_after(d, name)`: `name` matches `[a-z][a-z0-9_]{0,31}`
  and is prefixed with the script's name; `failed` and `stopped` are
  reserved. `0 ≤ d ≤ 86 400`; the event's time is the time of the call
  plus `d`. Like every effect, events are published only when the run
  succeeds (§3.4). At most 100 per run. There is no cancel: a receiver that
  may get a stale event checks `state` (e.g. a cycle number).
* `on(event("<script>.<name>"), "handler")`: top level only. Any script of
  the reactor's run may subscribe to any script's events, including its
  own. Subscribing to a script that is not in the run is allowed (the
  handler then never runs).
* **Delivery:** each subscriber gets each event once, queued with its
  timers in time order; a handler never interrupts another. A failed run
  consumes its event (no retry). A failed script receives nothing. At most
  1000 events wait per script (then the oldest is dropped with a warning).
* Queued and delayed events are part of the checkpoint: after a restart
  they are delivered, at once if their time has passed. A stop drops
  nothing; the events wait for the next start.
* `on(after(d), "h")` is the simpler form for a script's own steps: it calls
  one handler of the same script and is invisible to others.
* **Rule: every event chain starts at a timer and is finite.** A script must
  not rely on a chain of events (or one-shots) to keep itself running:
  something periodic (`on(every(..))`) starts each chain, and the chain
  ends. Events and one-shots can be lost in rare cases (a reactor process
  restart while an actuation is in flight, a full queue, a failed run that
  consumes its event); the next timer tick must bring the script back to
  normal operation. E.g. the cycle starts at its 60 s timer; if a
  `pumped_out` is lost, the stirrer stays off until the next cycle's.

---

## 4. Device variables

A reactor is a store of typed variables `<namespace>.<name>`. Scripts read
and write them **directly** — no `get`/`set`, no strings:

```rhai
let e = thermostat.target - temp.ir;   // read
heater.duty = 0.3;                      // write (must own "heater")
cycle.od = od;                          // write own export
```
This works in handlers **and** in helper functions. A local variable with
the same name as a namespace (e.g. `let temp = 5;`) shadows the namespace
inside its scope.

### 4.1 Namespaces

| Namespace | Kind | Owner |
|---|---|---|
| `heater`, `stir`, `uv`, `laser`, `led_a` … `led_i`, `led_v`, `pump1` … `pump4` | raw actuator resources | the owning script, a manual session (`manual:<id>`), or nobody |
| `temp` | sensors (read-only) | runtime |
| `od` | OD calibration | API / calibration action |
| `device` | device info (read-only) | runtime |
| `<script>` | that script's exports and options | the script |
| `state` | the running script's own persistent fields (§6) | the script |

Reserved (not usable as script names): all of the above plus `ev`,
`manual`, `runtime`, `hal`, `global`, `experiment`
(`chibio_api::RESERVED_NAMESPACES`).

### 4.2 Raw variables

| Variable | Type | Range / default | Behaviour (adapters, WP 2.4) |
|---|---|---|---|
| `heater.duty` | float | [0, 1], 0 | applied with a HAL TTL (`min(max_heat_ttl, 30 s)`), renewed every TTL/3 while the owner is healthy; HAL thermal interlock applies |
| `stir.level` | float | [0, 1], 0 | the HAL spins up (1.0 → 0.5 → 0.7 → level) when starting from 0; use **0.5** (legacy default) |
| `uv.level` | float | [0, 1], 0 | applied with a TTL (30 s), renewed while healthy |
| `laser.level` | float | [0, 1], 0 | the 650 nm laser outside measurements (unusual) |
| `led_a.level` … `led_i.level` | float | [0, 1], 0 | direct |
| `led_v.level` | float | [0, 1], 0 | virtual white: LEDB gets `min(1, led_b.level + led_v.level × led_v.scale)`, LEDI gets `min(1, led_i.level + led_v.level)` (legacy). Owning `led_v` requires owning `led_b` and `led_i` |
| `led_v.scale` | float | [0, 1], 0.4 | legacy `ScaleFactor` |
| `pump1.rate` … `pump4.rate` | float | [−1, 1], 0 | slow PWM: every `period` seconds the pump runs `|rate| × period` seconds (forward if > 0, reverse if < 0). Writing a new rate restarts the period at once (legacy). `±1` = continuous |
| `pump1.period` … `pump4.period` | float | [10, 300] s, 63 | legacy: cycle time 60 s × 1.05 |

All raw variables of owned resources persist (`persist: true`) and are
re-applied on resume and after a HAL `boot_epoch` change. They are
`record: true` for `heater.duty`, `stir.level` and `pump*.rate`.

### 4.3 Ownership
* `own(["heater", "pump1"])` takes the named resource namespaces for the
  whole run. Owning a namespace means owning all its variables.
* Ownership is held only while a script is **active**, and is exclusive
  across active scripts. A conflict is rejected at the **activation**
  (`ControlError::ResourceBusy`, naming the owner). A manual session
  (B8) yields resources to a script that is activated. Deactivation releases the
  resources (outputs go to their safe values).
* Writing a raw variable you do not own is an error: *"'heater.duty' is not
  owned by this script (owner: manual:<session>)"*.
* The runtime holds a HAL lease per script for its resources and keeps the
  hardware at the desired values only while the script is healthy (§7). When
  a script fails, its resources go to their safe values (0).

### 4.4 Sensors, calibration, info

| Variable | Type | Notes |
|---|---|---|
| `temp.internal`, `temp.external`, `temp.ir` | float, °C, read-only | refreshed every 10 s and by `read_temperatures()`; reading one before its first successful sample is an error (scripts start only after the first sample); a failed read keeps the last value; `record: true` (in every sample, so the temperature history does not depend on which script runs; a missing reading is not written, so the sample repeats the last value) |
| `temp.age` | float, s, read-only | age of the newest IR value |
| `od_calibration.zero` | float, 0 … 100000 (script export) | legacy `OD0`: raw laser reading of a blank, measured per experiment by `std/od_calibration` (§11) |
| `od.cal_a`, `od.cal_b` | float, 0.226 / 1.833 | legacy `LASERa` / `LASERb` |
| `od.raw` | float, read-only | the last raw laser reading of `measure_od_raw` |
| `device.id` | string | the device ID |
| `device.slot` | string | `"M0"` … (changes if the reactor is moved) |
| `device.led_version` | int | 1 or 2 |
| `device.boot_epoch` | int | HAL re-initialisation counter |

### 4.5 Writes are checked
Writes take effect when the handler returns (§3.4). Every write checks ownership, type and range against the metadata, and
fails with an ordinary script error: *"'heater.duty' = 3: must be between 0
and 1"*, *"heater.duty must be a number, not text"*, *"unknown variable
'temp.irr'"*, *"'cycle.mode' is an option and
read-only for the script"*. Ints are accepted for floats (`heater.duty = 1`);
non-finite floats are rejected.

---

## 5. Native functions

Available in handlers and helpers (not at the top level, except `every`,
`after`, `on`, `export`, `option`, `own`, `log`).

| Function | Returns | Notes |
|---|---|---|
| `now()` | float | current experiment time (s) |
| `wall_now()` | int | wall clock, epoch ms (tentative while the clock is unconfirmed) |
| `clock_confirmed()` | bool | whether wall time is trusted |
| `measure_od_readings(n)` | array of float | the `n` (1–16) raw laser readings themselves, in order, as `measure_od_raw` takes them (same protocol; sets `od.raw` to their mean). For a measurement procedure that converts each reading to an OD and averages the ODs, as legacy and `cycle` do |
| `measure_od_raw(n)` | float | the mean of `n` (1–16) raw laser readings, 0.25 s apart (legacy: n = 4). Each: laser 0.5, band `CLEAR`, gain 1, 255 steps, `exclusive_optics`. Sets `od.raw`. The conversion to an OD is the script's (`cycle`, per reading: `r = log10(zero / raw)`, `od = od.cal_b·r + od.cal_a·r²`, `raw ≤ 0.001` → 0, with `od_calibration.zero`) |
| `measure_spectrum(bands, gain, steps)` | map | e.g. `measure_spectrum(["nm510", "CLEAR"], 10, 255)` → `#{nm510: 1234, CLEAR: 5678}`; no illumination |
| `measure_spectrum(bands, gain, steps, illumination)` | map | `illumination` = `#{LEDD: 0.1}` (LEDA…LEDI, LASER650); always `exclusive_optics` |
| `measure_fp(led, bands, gain)` | map | legacy `MeasureFP`: `led` like `"LEDD"` at 0.1, `bands` = `[base, emit1, emit2]` (1–3), 255 steps; returns `#{base: b, emit: [e1/b, e2/b]}` (ratios; raw counts if `b == 0`) |
| `measure_fp(led, bands, gain, level)` | map | same with an explicit LED level |
| `read_temperatures()` | map | fresh read: `#{internal, external, ir, ir_glitch}` (missing ones are `()`; `ir_glitch` is true if the HAL's glitch filter replaced a raw IR reading above 100 °C by the previous value); also updates `temp.*` |
| `record(map)` | () | add a sample record with keys `<script>.<key>`; values must be numbers, bools or strings; written when the run commits (§3.4) |
| `log(msg)`, `log_warn(msg)`, `log_error(msg)` | () | process log; warn/error also become `script_log` events and UI alerts. Pass a string: `log(x)` with a *number* is Rhai's logarithm |
| `pump_run(ns, seconds)`, `pump_run(ns, seconds, opts)` | () | HAL-timed pump run (§5.1); `opts`: `dir` (1 / −1), `done` |
| `pulse(ns, level, seconds)`, `pulse(ns, level, seconds, opts)` | () | HAL-timed pulse of an LED, `uv` or `laser` (§5.1); `opts`: `done` |
| `clamp(x, lo, hi)` | float | convenience |
| `deactivate()` | () | switches this script off (self-deactivation): after the run's effects are committed the script is deactivated like by the user (`script_deactivated {by: "self"}`) |

Measurements are atomic HAL operations; they never see another script's
lights. They take time (an OD reading ≈ 1 s); only this script waits.

### 5.1 Timed actions: `pump_run` and `pulse`

```rhai
pump_run("pump2", 5.7, #{ dir: 1, done: "pumpout_done" });  // pump2 for 5.7 s
pulse("led_d", 0.1, 12.0);                                   // LEDD at 0.1 for 12 s
on(event("cycle.pumpout_done"), "handle_pumpout_done");      // (top level)
```

The HAL switches the resource on and, at the deadline, off again: the
duration does not depend on the script, the runtime or the RPC latency.
* **Issued when the run commits** (§3.4), in call order; a failed run
  starts nothing.
* The script must own `ns`: `pump1` … `pump4` for `pump_run`; `led_a` …
  `led_i`, `uv`, `laser` for `pulse` (not `led_v`, `stir`, `heater`).
  `0 < seconds ≤ 86 400`; the HAL's own limits apply on top (pumps
  `max_pump_run`, 300 s; pulses `max_pulse`, 3600 s). `pulse` level in
  (0, 1].
* The resource's `pumpN.rate` / `<ns>.level` must be 0 (else the slow PWM
  or the output reconciliation would fight the action); it stays 0 while
  the action runs. A new action on the same resource replaces the running
  one.
* `done: "x"`: when the action ends, for whatever reason, the event
  `<script>.x` is emitted (§3.6; subscribe with
  `on(event("<script>.x"), ..)`), with `ev.time` = when it stopped.
* An action that ends early — the HAL stopped it (`stopped`, `lease_lost`,
  `fault`: device faulted / absent, emergency off) or restarted — is a
  warning in the script's log, e.g. `pump2 ended early (fault) after 2.1 s
  of 5.7 s`; one the HAL rejects is an error there. Either way its `done`
  event still comes (for a rejected one at once), so the chain continues.
  Being replaced by the script's own next action is not a warning.
* Not delivered after a **reactor process** restart: actions in flight then
  end without a `done` event (the HAL still stops them on time). Hence
  the rule of §3.6: a chain of events must start at a timer.

---

## 6. The `persist` and `state` namespaces (private memory)

* A script has two **private** maps, both declared at the top level by their
  defaults, both checkpointed and restored on resume, both working
  everywhere (handlers and helpers):
  * `persist.x` keeps its value for the whole experiment, across
    deactivation and re-activation: controller integrals, histories,
    counters, a calibration's zero.
  * `state.x` is set back to its default whenever the script is
    **deactivated** (by the user, by itself, by a failure, by
    `deactivate_all` or at the end of the experiment, in every reactor
    state): per-activation bookkeeping (the time a cycle started, whether a
    warning was given). Resume restores it if the script was active.
* A name is declared in one of the two maps only. The rules below apply to
  both (the text says `state`).
* **Declaration:** assigning `state.x = <default>` (or `persist.x`) at the
  top level declares `x`. After loading, only declared fields exist: writing
  or reading an undeclared field is an error (*"persist.integal is not
  declared (declared: integral, last_target)"*).
* **Types:** each field keeps the type of its default; ints and floats
  convert into each other; assigning another type is an error. Allowed:
  numbers, bools, strings, and arrays/maps of those (contents not
  type-checked, only size-limited). Function pointers, timestamps and other
  objects are rejected.
* **Mutation works in place:** `state.count += 1`, `state.list.push(x)`,
  `state.m.x = 3`.
* **Transactions:** changes go to a working copy; when a handler run
  **completes**, it becomes the committed state (and is checkpointed, at most
  once per minute). If the run fails or is stopped, the working copy is
  discarded. A crash mid-handler loses that run's changes; the handler runs
  again from the top at its next event.
* **Restore:** on restart the top level runs (declaring fields with their
  defaults), then the saved values overwrite them. Saved fields that are no
  longer declared are dropped (`state_field_dropped` event); newly declared
  fields keep their defaults.
* The committed state is visible (read-only) through the API for debugging.

---

## 7. Limits, deadlines and failures

| Limit | Value |
|---|---|
| Operations between two blocking runtime calls (`measure_*`, `read_temperatures`) | 1 000 000 (then "too many operations") |
| Call depth | 32 |
| String length | 64 KiB |
| Array / map size | 10 000 elements |
| Serialised `state` | 256 KiB |
| Handler run duration (including measurements) | `every`: its period; `after`: 600 s |
| Consecutive failures before `Failed` | 3 |

* A **handler error** (any Rhai error, a failed check, a HAL error from a
  measurement, a deadline) ends that run, discards all its effects (§3.4),
  and writes a `script_error` event. The script keeps running.
* After **3 consecutive failed runs**, or a run exceeding its deadline, the
  script becomes **`Failed`**: its threads stop, its ownership is released
  (outputs go safe), a `script_failed` event is written, and the UI shows the
  error. Other scripts are unaffected — the thermostat keeps going when the
  cycle fails. A failed script stays failed across restarts until the run is
  deactivated and activated again (which clears the failure). A failed
  script is inactive.
* **Deactivating** a script sets a stop flag: a blocking call returns at once and
  every runtime call fails with a termination error, so handlers unwind quickly.
* Panics in native functions are caught and become script errors.
* Scripts cannot access files, the network or the clock other than through
  the functions above.

---

## 8. Lifecycle as seen from a script

1. **Join** (once per experiment): the sources are snapshotted and loaded
   (top level run, variables declared), every script is `Inactive`. `t_exp`
   runs from here to the end of the experiment.
2. **Activation** (`activate_script`): the **activation check** runs first,
   if the script declares one with `on(activate, "handler")`. It is
   read-only: no hardware, no writes, no `emit`, no `state`/`persist`
   changes (an attempt is an error); reading variables and `now()` is fine.
   A throw refuses the activation (`ControlError::Script` with the message).
   Then the ownership is taken (`ResourceBusy` names the owner; a manual
   session yields) and the script runs: every `every` handler at once, with
   `ev.first = true` only if it never ran in this experiment.
3. **Deactivation** (`deactivate_script`, `deactivate_all`, `deactivate()`
   in a script, a failure, the end of the experiment): the stop flag ends a
   running handler, its effects are discarded (after `deactivate()` the run's
   effects are committed first), queued events and one-shots are dropped,
   resources are released, `state` and the `persist: false` exports go back
   to their defaults; `persist` and the other exports are kept. Accepted in
   every state of a joined reactor, also while paused or waiting for the
   device.
4. **Resume** after a restart: load, restore `persist`, `state` and
   variables, claim and re-apply outputs of the scripts that were active
   (the check does not run again), then due handlers run once (`ev.missed`,
   `ev.dt`, `ev.dt_reliable`).
5. **Device faulted/absent or HAL down:** handlers are not run (the reactor
   is `Paused`), memory is kept; on recovery, due handlers run once.

---

## 9. Worked examples

### 9.1 Thermostat (port of legacy `Thermostat()`)
```rhai
// thermostat.rhai — PI + MPC heater control, every 30 s.
export("target", #{ unit: "°C", min: 0.0, max: 50.0, default: 37.0,
                    writable: true, record: true, role: "temperature_setpoint",
                    description: "Culture temperature setpoint" });
own(["heater"]);
on(every(30.0), "handle_tick");

persist.integral = 0.0;
persist.last_target = -1.0;

const MPC_GAIN = 2.5;

fn handle_tick(ev) {
    let t = read_temperatures();
    // Simplified: std/thermostat.rhai instead keeps heating with a decaying
    // integral only (no P, no MPC) while the IR reading is missing or
    // implausible: the duty reaches 0 within 50 runs (25 min).
    if t.ir == () { return; }
    let current = t.ir;
    let target = thermostat.target;

    // MPC term: incoming media cooler than the culture needs more heat.
    // (Legacy multiplied by OD.ON; here pump1.rate is 0 when the turbidostat is off.)
    let mpc = 0.0;
    if temp.external > 0.0 {
        mpc = MPC_GAIN * (current - temp.external) * pump1.rate;
    }

    // PI term (legacy constants; dt = the nominal 30 s period).
    let e = target - current;
    let i = persist.integral;
    let p = 0.0;
    if e.abs() < 2.0 {
        i += 0.0005 * 30.0 * e;
        p = 0.25 * e;
    } else {
        p = 0.5 * e;
    }
    if (target - persist.last_target).abs() > 2.0 { i = 0.0; }   // big setpoint jump resets
    i = clamp(i, 0.0, 1.0);
    persist.integral = i;
    persist.last_target = target;

    heater.duty = clamp(p + i + mpc, 0.0, 1.0);
}
```

### 9.2 Measurement / turbidostat cycle (simplified)
```rhai
// cycle.rhai, simplified — every 60 s: settle, measure OD, regulate pumps
// (legacy runExperiment + RegulateOD). The standard script also waits for the
// previous cycle's end (a 5 s tick with start conditions, docs/EVENTS.md §6).
own(["stir", "pump1", "pump2"]);
option("mode", #{ default: "turbidostat", description: "turbidostat | chemostat | off" });
option("chemostat_rate", #{ min: 0.0, max: 1.0, default: 0.1 });
option("stir_level", #{ min: 0.0, max: 1.0, default: 0.5 });
option("volume_ml", #{ unit: "ml", min: 1.0, max: 50.0, default: 20.0 });
export("od_target", #{ min: 0.0, max: 10.0, default: 0.5, writable: true, record: true });
export("od", #{ default: 0.0, record: true });
on(every(60.0), "handle_cycle_start");

state.cycles = 0;
persist.integral = 0.0;
persist.integral2 = 0.0;
state.last_od = -1.0;
state.pump1_history = [];          // last 10 pump1 rates (pastpumping check)
state.dt = 0.0;                    // the current cycle's ev.dt / ev.dt_reliable
state.dt_reliable = false;

// A handler's writes take effect when it returns, so every wait ends a
// handler and the next step continues in another one (state carries data).
fn handle_cycle_start(ev) {
    stir.level = 0.0;
    state.dt = ev.dt;
    state.dt_reliable = ev.dt_reliable;
    on(after(5.0), "handle_settled");              // let the liquid settle
}

fn handle_settled(ev) {
    // Simplified: a fixed zero; std/cycle.rhai uses the experiment's od_calibration.zero.
    let raw = measure_od_raw(4);
    let ca = od.cal_a;                        // read the namespace before a local `od` shadows it
    let cb = od.cal_b;
    let r = (65000.0 / raw).ln() / 2.302585092994046;
    let od = cb * r + ca * r * r;
    cycle.od = od;

    let p1 = regulate(od);
    pump1.rate = p1;
    pump2.rate = if state.cycles % 5 == 1 { 0.25 } else { p1 * 4.0 + 0.07 };
    if state.cycles > 15 && p1 == 0.0 && state.pump1_history.all(|x| x == 0.0) {
        pump1.rate = 0.0;
        pump2.rate = 0.0;                          // nothing added recently
    }
    state.pump1_history.push(p1);
    if state.pump1_history.len() > 10 { state.pump1_history.remove(0); }

    state.last_od = od;
    state.cycles += 1;
    // Pump out as one HAL-timed run (no stirring meanwhile, stir is 0).
    let t2 = pump2.period * pump2.rate.abs();
    pump2.rate = 0.0;                              // pump_run needs rate 0
    if t2 > 0.0 {
        pump_run("pump2", t2, #{ done: "pumpout_done" });
    } else {
        on(after(0.5), "handle_pumped_out");
    }
}

fn handle_pumpout_done(ev) {                       // on(event("cycle.pumpout_done"), ..)
    on(after(0.5), "handle_pumped_out");
}

fn handle_pumped_out(ev) {
    stir.level = cycle.stir_level;
}

fn regulate(od) {
    if cycle.mode == "off" { return 0.0; }
    if cycle.mode == "chemostat" { return cycle.chemostat_rate; }
    if state.cycles < 3 || state.last_od < 0.0 || !state.dt_reliable || state.dt <= 0.0 { return 0.0; }

    let target = if cycle.od_target <= 0.0 { 0.000001 } else { cycle.od_target };
    let percent_per_min = 4.0 * 60.0 / cycle.volume_ml;
    let minutes = state.dt / 60.0;
    let growth = if od > 0.0 { (target / od).ln() / minutes } else { 0.0 };
    let p1 = -growth / percent_per_min;

    let err = od - target;
    let d = od - state.last_od;
    if err < 0.01 { persist.integral = 0.0; }
    else if d.abs() < 0.05 && err > 0.025 { persist.integral += 0.1 * err; }
    if err.abs() > 0.1 && d.abs() < 0.05 { persist.integral2 = 0.0; }
    else if d.abs() < 0.1 { persist.integral2 += 0.01 * err; p1 *= 0.7; }
    p1 += persist.integral + persist.integral2;
    if d > 0.04 { p1 = 0.0; }
    clamp(p1, 0.0, 0.02)
}
```
The standard library's `cycle.rhai` (WP 3.3) also covers zigzag growth-rate
estimation, fluorescence measurements and the custom programs, and is
checked against the legacy characterisation vectors.

---

## 10. Implementation notes (WP 3.1)

Decisions made while implementing the runtime (`chibio-control::runtime`);
they refine the rules above.

* **Rhai keywords.** `export` (a Rhai module keyword) and `default` (a word
  Rhai reserves) are freed by the runtime's tokenizer, so `export(..)` and
  `#{ default: .. }` work as documented. Other reserved words (`go`,
  `match`, `case`, `new`, `var`, …) may be used as variable and map-key
  names but **not as function / handler names** (Rhai rejects them there).
* **Modules, `eval`, time.** `import` resolves nothing and `eval` is
  disabled; Rhai's own `timestamp()` and its real-time `sleep` are not
  available — use `now()`, `wall_now()` and `on(after(s), ..)`.
* **Budgets.** The operation count is reset only
  by *blocking* runtime calls (`measure_*`, `read_temperatures`);
  reading or writing variables, `log`, `record` do not reset them. Stops,
  deadlines and budget overruns are termination errors: `try`/`catch` cannot
  catch them.
* **Deadlines.** A run that reaches its deadline fails the script (the run
  must *finish* within the period). A wedged native call is detected by a monitor thread.
* **Constants** are visible directly in handlers and helpers, and as
  `global::NAME`.
* **`state` types.** A field declared with an int default accepts floats only
  when they are integral (`state.n = 3.0` stores 3; `state.n = 2.5` is an
  error — declare `state.x = 0.0` for a float). `()` is allowed inside arrays
  and maps (JSON `null`) but not as a field value. Device-variable writes are
  not transactional: a failed run's writes to device variables stay.
* **`on(after(d), ..)` inside a handler** schedules the one-shot only if the
  run completes (like `state`); a failed run's one-shots are discarded.
* **Timers on restore.** Saved timers continue; an `every` handler without a
  saved timer is due at once; a top-level `after` one-shot without a saved
  timer already ran and is not rescheduled. A handler's run history (for
  `ev.dt` / `ev.first`) is persisted only while it has a pending timer.
* **Sensors.** Reading `temp.internal` / `temp.external` / `temp.ir` before
  their first successful sample is a script error.
* **`record(#{..})`** keys must be identifiers; values finite numbers, bools
  or strings.
* **`print` / `debug`** go to the process log (info level).
* **Paused runs.** Failures of a run that overlaps a pause (device faulted /
  absent) do not count towards `Failed`.

---

## 11. Standard library (WP 3.3)

Library scripts live in `scripts/std/`; each file's header documents its
variables, ownership, behaviour and deviations from legacy. The standard run
attaches `thermostat`, `od_calibration`, `cycle` and (optionally) `light`; `cycle` refuses its activation until `od_calibration.calibrated`. Tests:
`crates/chibio-control/src/runtime/tests/std_scripts.rs` (replay of
`tests/fixtures/vectors/*.json`, 48 h simulation).

Algorithm math lives in **pure functions** (map in, map out) inside the
scripts (`regulate_od`, `zigzag_step`, `c1_step` …); the
tests call them through the runtime's engine.

| Script | Owns | Variables (E = export, O = option) |
|---|---|---|
| `thermostat` | `heater` | E `target` (writable, `temperature_setpoint`, default 37 → capped); the legacy on/off switch is the activation, the duty is `heater.duty`. Every 30 s; reads `temp.external`, `pump1.rate`. Without a usable IR reading (none, or `ir_glitch`) its duty is the integral term alone, decaying by 0.02 per run (0 within 50 runs, 25 min), until one returns. E `thermalized` (read-only, `persist: false`): true once the smoothed IR temperature (first-order IIR filter, time constant 120 s; one outlier of ±1 °C does not matter) has been within 0.5 °C of `target` for 300 s (script constants, not options); a target change needs no special handling (the smoothed temperature must reach the new target); false on a blind run (filter not updated, hold restarts), outside the tolerance, and after every (de)activation (filter reset) |
| `od_calibration` | `stir` | the OD calibration of the experiment (docs/UI-BACKEND.md B2). O `true_od` (0), `rel_tol` (0.003), `n_min` (10, window), `interval_s` (30), `stir_level` (0.5); E `zero`, `calibrated`, `calibrated_at` (experiment time in s, `now()`, of the last accepted calibration; -1 before; all three persisted for the experiment), E `status` (`idle`/`waiting_temperature`/`measuring`; reset to `idle` by the self-deactivation, a finished calibration shows in `calibrated`), `readings`, `mean`, `std_error`, `slope`, `message` (`persist: false`). Waits for `thermostat.thermalized`, measures every `interval_s` (stirrer off 5 s, 4 laser readings), settles when the last `n_min` readings have `sd/√n ≤ rel_tol·mean` and a drift over the window `≤ rel_tol·mean`; then computes `zero` by the inverse of the OD formula, writes `record(#{zero, raw, true_od})`, emits `settled` and deactivates itself. A zero outside 0 … 100000 is rejected (the script keeps measuring and warns once). No timeout: the user cancels by deactivating |
| `cycle` | `stir`, `pump1`, `pump2` | O `mode` (`turbidostat`/`chemostat`/`off`), E `od_target` (writable), O `chemostat_p1`, O `zigzag`, `zigzag_width`, O `volume_ml`, O `stir_on`, `stir_level`, O `min_mix_s`, O `pump1_direction`, `pump2_direction`, O `fp1_*`, `fp2_*`, `fp3_*` (`enabled`, `led`, `base_band`, `emit1_band`, `emit2_band` (`"OFF"` = unused), `gain`), E `od`, `growth_rate`, `fpN_base`/`fpN_emit1`/`fpN_emit2`, E `cycles`. Every 60 s, later if the previous cycle's pump-out has not ended or the culture has not been stirred for `min_mix_s` since (checked on a 5 s tick); one `record()` row per cycle (temperatures are recorded as `temp.*`, not by the script). Emits `started`, `measured`, `pumped_out` |
| `light` | `led_a`…`led_g`, `laser` | O `enabled`, `led` (`"LEDA"`…`"LEDG"`, `"LASER650"`), `level`; E `active`. Needs `cycle`: on at `cycle.measured`, off at `cycle.started` (or 60 s after the last `measured`) |
| `custom/c1` | `led_d`, `led_f` | optogenetic control of `cycle.fp1_emit1`: O `setpoint`, `balance`, `ki`, `kp`, `green_level`, `red_level`. Excludes `light` |
| `custom/c2`, `c3` | `uv` | UV integral control of `cycle.growth_rate`: O `setpoint`, `kp`, `ki` (c3: `ki2`) |
| `custom/c4` | `uv` | exponential UV: O `rategain`, `start` |
| `custom/c5`, `c6` | `uv` | UV dosing every 300 cycles: O `dose0`, `start`, `max_dose_s` (c6: at most 3 doublings) |

Coordination between scripts uses the cycle's events (§3.6) and exported
variables:
* `light` switches its LED on at `cycle.measured` and off at
  `cycle.started`.
* `c1`–`c4` run once per cycle at `cycle.measured` (reading `cycle.fp1_emit1`,
  `cycle.growth_rate`, …); `c5`, `c6` at `cycle.pumped_out` (legacy: after
  pump2's on-time), i.e. 0.5 s after pump2's timed run has ended. The custom programs replace the legacy
  `InputParameters_M?.csv` by options (`kp`, `ki`, …) that can be changed
  through the API at any time.

Notes for script authors learnt while writing the library:
* Rhai's default expression-depth limit is 32 (16 inside functions) in debug
  builds: keep handlers shallow (helper functions instead of nested loops).
* Map keys `switch`, `if` … cannot be used unquoted (`#{ switch: 1 }` is a
  syntax error); `default` and `export` work (§10).
* There is no `sleep`: the cycle's settle time and the light's off-time
  are `on(after(..))` one-shots (§3.3); the cycle's pump-out and the custom
  programs' LED / UV on-times are HAL-timed `pump_run` / `pulse` (§5.1).
