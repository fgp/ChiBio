# ChiBioSquared: control scripts

Everything that controls a culture in ChiBioSquared (the thermostat, the
measurement cycle, the turbidostat, light programs) is a **Rhai script**
attached to a reactor. This document is the reference of the scripting API
and the guide for writing scripts. The standard scripts are in
[`scripts/std/`](../scripts/std/); they are described in section 10.

Related documents: [design.md](design.md) ("Reactor process",
"Experiments and data", "Time") for the runtime around the scripts,
[hal.md](hal.md) for the hardware layer and its safety mechanisms,
[usermanual.md](usermanual.md) for the user's view, and
[legacy-architecture.md](legacy-architecture.md) for the legacy Python
system (`app.py`) that the standard scripts port.

Rhai itself is documented at <https://rhai.rs/book/>.

---

## 1. Scripts at a glance

* A script is one `.rhai` file. Its **name** is the file's stem
  (`thermostat` for `std/thermostat.rhai`); it must match
  `[a-z][a-z0-9_]{0,31}` and must not be a reserved namespace (section 4).
  The name is also the namespace of the script's variables: the script
  writes its export `target` as `thermostat.target`, so it must be attached
  under the name it uses for itself.
* A reactor **joins** an experiment with a set of scripts. At the join the
  sources are copied into the experiment's database; later edits to the
  library have no effect on that experiment.
* After the join every script is **inactive**: its variables exist (options
  and writable exports can be set), but it runs nothing and owns nothing.
  The user **activates** and deactivates scripts one by one. Switching a
  controller on or off *is* the activation; the standard scripts have no
  `enabled` option for that.
* A script has two parts:
  * the **top level**: declarations only, run when the script is loaded;
  * **functions**: handlers, which run on events, and helpers.
* A script never waits. A handler does a short piece of work and returns;
  whatever comes later is another handler, started by a timer, an event
  or the result of a measurement (section 9, "continuation-passing style").
* Each active script runs on its own thread. Handlers of one script never
  overlap; different scripts run in parallel and talk through exported
  variables and named events.
* A handler run is a transaction: all its effects apply together when it
  returns, or not at all (section 3).

```rhai
// A minimal script, attached as `blink`: LED D on for 10 s every minute.
describe(#{ title: "Blink", description: "LED D for 10 s every minute." });
own(["led_d"]);
option("level", #{ default: 0.1, min: 0.0, max: 1.0, label: "Intensity" });
export("pulses", #{ default: 0, record: true, label: "Pulses given" });
persist.pulses = 0;
on(every(60.0), "handle_tick");

fn handle_tick(info) {
    if blink.level > 0.0 { pulse("led_d", blink.level, 10.0); }  // timed by the HAL
    persist.pulses += 1;
    blink.pulses = persist.pulses;
}
```

---

## 2. Declarations (export, option, describe, needs)

The top level of a script may contain only the following. It runs when the
script is loaded: for the library listing, for the validation of a
configuration, at the join, and again at every start of the reactor
process.

| Statement | Meaning |
|---|---|
| `describe(#{ title, description, standard })` | what the script is, for the script library (2.2) |
| `needs(["name", ...])` | scripts that must be attached together with this one (2.2) |
| `own(["ns", ...])` | the raw resource namespaces the script controls while it is active (section 4) |
| `export("name", meta)` | declares the exported variable `<script>.<name>` (2.1) |
| `option("name", meta)` | declares the user option `<script>.<name>` (2.1) |
| `condition("name")` | an event of this script that other scripts can hold (section 3.6) |
| `on(event, "handler")` | registers a handler for a timer or an event (section 3) |
| `on(activate, "handler")` | declares the activation check (section 8); at most once |
| `persist.x = default;` / `state.x = default;` | declares a field of the private memory (section 6) |
| `const NAME = value;` | a constant, visible in all functions (also as `global::NAME`) |
| `fn name(...) { ... }` | a function |

`needs`, `own` and `describe` may be called several times (the lists
accumulate, `describe` overwrites the keys given).

Rules; a violation is a load error, reported with line and column:

* **No `let` at the top level.** A value there would silently not be kept.
  Use `const`, `persist.x` or `state.x`.
* **No hardware, no writes.** Measurements, `record`, `emit`, `pump_run`,
  `pulse`, `now()` and writes to device variables are not available while
  loading. Only the declarations above, `log`, `log_warn`, `log_error` and
  `clamp` are.
* Every handler named in `on(..)` must exist and take exactly one
  parameter (`info`).
* Declared names match `[a-z][a-z0-9_]{0,31}` and are unique within the
  script. A name is declared either in `persist` or in `state`, not both.
* `own` accepts only raw resource namespaces (section 4). Owning `led_v`
  requires owning `led_b` and `led_i` as well.
* `needs` takes script names; a script cannot need itself.
* `import` resolves nothing and `eval` is disabled: a script is one file.

### 2.1 `export(name, meta)` and `option(name, meta)`

Both declare a variable `<script>.<name>` in the reactor's variable store,
visible to the web UI, `chibioctl` and all scripts of the reactor.

* An **export** is an output of the script (`cycle.od`,
  `thermostat.thermalized`). The script writes it. The API (web UI,
  `chibioctl reactor <dev> set`) and the other scripts of the reactor can
  write it only if it is declared `writable: true`; such an export is a
  set-point that the user and any script may change (`thermostat.target`,
  `cycle.od_target`).
* An **option** is a user parameter (`cycle.mode`, `light.level`). The API
  can always write it; **the script cannot** (an attempt is an error).

There are no per-run initial values. A variable starts at its `default`
(or, after a restart, at its saved value); the user sets options while the
script is inactive or active, and the script reads the current value each
time it needs it.

`meta` is a map with these keys; an unknown key is a load error.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `default` | float, int, bool or string | **required** | the initial value; it also fixes the variable's type |
| `unit` | string | none | display unit (`"°C"`, `"s"`, `"OD"`); also used in range error messages |
| `min`, `max` | number | none | inclusive range, numbers only; enforced on every write |
| `writable` | bool | export: `false`; option: always `true` | the API may write it, and for an export every script |
| `record` | bool | `false` | the value is part of the sample records (section 5, "Recording") |
| `persist` | bool | `true` | the value is saved in checkpoints and restored after a restart; with `false` an export also goes back to its default at every deactivation (section 6) |
| `role` | string | none | only `"temperature_setpoint"`: the variable must be a float, and its range and default are clamped into the HAL's set-point cap (0 to 50 °C by default). A write above the cap is rejected, from scripts and from the API alike |
| `description` | string | none | a sentence for the UI |
| `label` | string | none | short display name ("OD target"); the UI falls back to the variable's name |
| `group` | string | none | grouping within the script's panel ("Pumps", "FP 1") |
| `advanced` | bool | `false` | kept out of the main controls (gains, counters) |
| `choices` | array of strings or ints | none | the allowed values, of the same type as `default`, which must be one of them. **Enforced** on every write; the UI shows a selector |
| `step` | number > 0 | none | step of a numeric input, numbers only |
| `precision` | int 0..9 | none | decimals shown, numbers only |

`label`, `group`, `advanced`, `step` and `precision` do not affect the
runtime; they exist so that the web UI can build a script's controls from
its declarations alone. The UI holds no knowledge of a particular script.
The standard scripts give every option and export a `label` and a `group`.

### 2.2 `describe`, `needs` and the script library

* `describe(#{ title: "Cycle", description: "...", standard: true })`: the
  display title (default: the script's name), a sentence about the script,
  and whether it is preselected for a new reactor. All keys are optional.
* `needs(["od_calibration"])`: scripts that must be attached with this
  one. A script declares the scripts whose variables or events it uses:
  a namespace is known to a script only if a script of that name is in the
  set, so `od_calibration.calibrated` is an error without it. `needs` does
  not order or activate anything.

**The library** is every `*.rhai` file under the reactor's script directory
(up to three directory levels, hidden files skipped), each loaded alone
and without side effects. An entry carries the path, title, description,
`standard`, `needs`, the owned resources, and the options and exports with
their full metadata. A file that does not load is listed with its error.
The standard scripts come first, the rest by path.

**Validation.** The configuration of a join (a list of scripts, each from
the library or given as source text) is checked before anything is
attached; the same check is available on its own as a dry run.

| Finding | Kind |
|---|---|
| no scripts; a name used twice | error |
| a script that cannot be read or does not load (syntax, top-level rules, invalid name); a library path that is absolute or contains `..` | error |
| a `needs` entry that is not in the set | error |
| two or more scripts own the same resource | warning: only one of them can be active at a time |

A join with errors is refused. Ownership conflicts are warnings because
ownership is taken at the activation, not at the join; a script and one it
`needs` are not reported, since they take turns by design
(`od_calibration` and `cycle` share the stirrer).

---

## 3. Events and handlers

A script runs only in **handlers**: functions with the parameter `info`
(3.2), and after it those for the arguments that come with the event,
registered with `on(<event>, "<handler>")`.

```rhai
on(every(60.0), "handle_tick");                  // top level: a repeating timer
on(after(10.0), "handle_warmed_up");             // top level or in a handler: a one-shot
on(event("cycle.measured"), "handle_measured");  // top level: a named event
on(activate, "check_calibrated");                // top level: the activation check
```

By convention a handler is called `handle_<what has happened>`
(`handle_tick`, `handle_settled`, `handle_pumped_out`), so that handlers
stand out from helpers. The runtime does not enforce this.

### 3.1 Event sources

| Form | Where | Meaning |
|---|---|---|
| `on(every(p), h)` | top level only | `h` runs every `p` seconds, `p` ≥ 1.0. The first run is due at once when the script is activated; later runs are due at `t0 + k·p`, `t0` being the activation time |
| `on(after(d), h)` | top level | a one-shot `d` seconds (`d` ≥ 0) after each activation |
| `on(after(d), h)`, `on(after(d), h, args..)` | inside a handler | a one-shot `d` seconds after the start of the run, scheduled when the run returns. This is how a sequence continues after a wait |
| `on(event("<script>.<name>"), h)` | top level only | `h` runs once for every occurrence of the named event. The full name is required. Any script of the reactor may subscribe to any script's events, including its own; subscribing to a script that is not attached is allowed (the handler never runs) |
| `on(updated("<variable>"), h)` | top level only | `h(info, value)` runs after every write of the variable, whoever writes it (a script, the user, the runtime) and also if the value stays the same. The full name (`hw.temp.ir`, `cycle.od`; section 4) of an existing variable is expected. A script that writes several variables in one run causes one event each; a failed run causes none |
| `on(released("<name>"), h)` | top level only | `h` runs when a condition of this script is released (section 3.6) |
| `on(activate, h)` | top level only | not an event: `h` is the activation check (section 8) |

Named events come from two places:

| Origin | Call | Time of the event |
|---|---|---|
| a script | `emit("name")`, `emit("name", args..)` | the start of the run |
| a script | `emit_after(d, "name")`, `emit_after(d, "name", args..)`, 0 ≤ `d` ≤ 86 400 | the start of the run plus `d` |
| the end of a timed action | `pump_run(.., #{ done: "name" })`, `pulse(.., #{ done: "name" })`, with `args: [..]` if wanted (section 5) | when the HAL stopped the action |

In all three cases the event is called `<script>.<name>` after the script
that made the call. `name` matches `[a-z][a-z0-9_]{0,31}`; `failed` and
`stopped` are reserved. `emit` and `emit_after` are available in handlers
only. There is no way to cancel an event or a one-shot.

**Events can carry arguments**, and so can one-shots: the handler gets them
after `info`.

```rhai
emit("dosed", 30.0, 4);
fn handle_dosed(info, seconds, dose) { log(`dose ${dose}: ${seconds} s`); }
```

* At most 4 arguments of plain data, as in `persist` (section 6): numbers,
  bools, strings, `()`, arrays and maps of those; at most 16 KiB serialised.
  They are a snapshot from the time of the call, and every subscriber gets
  its own copy.
* A handler may take fewer arguments than it is sent (it gets the first
  ones) or more (those are `()`).
* They wait with the event, also across a restart of the reactor process.

The standard scripts' events carry none: what happened is read from
exported variables (`cycle.measured` → `cycle.od`, `cycle.cycles`). Those
are the current values, not a snapshot: a subscriber that may lag checks a
counter that the emitter exports (`cycle.cycles`).

Events are scoped to one reactor, and they are not written to the
experiment's records.

### 3.2 The argument `info`

Always:

| Field | Type | Meaning |
|---|---|---|
| `info.handler` | string | the handler's name |
| `info.time` | float | when it happened, in experiment time (s): when the timer or one-shot was due, the event occurred or the measurement ended. `now() - info.time` is the delay |

For timers and one-shots (`every`, `after`):

| Field | Type | Meaning |
|---|---|---|
| `info.scheduled` | float | the due time (the same as `info.time`) |
| `info.dt` | float | seconds since the previous run of this handler started; 0.0 on its first run. Includes time during which the script was inactive, the reactor was paused or the process was down |
| `info.missed` | int | due times of an `every` timer that were skipped since the previous run |
| `info.first` | bool | this handler has never run before in this experiment |
| `info.dt_reliable` | bool | `false` only on the first run after a restart of the reactor process made while the wall clock was not yet confirmed: the downtime is then unknown, `dt` assumes it was 0, and `missed` is 0 |

For a named event:

| Field | Type | Meaning |
|---|---|---|
| `info.event` | string | the full name, e.g. `"cycle.measured"` |
| `info.source` | string | the emitting script |

For a measurement (section 5.2; the result is the next argument):

| Field | Type | Meaning |
|---|---|---|
| `info.error` | string or `()` | `()`, or what failed |

For the activation check, `info` has the timer fields with `dt` 0 and
`missed` 0.

### 3.3 Timing rules

* All times are **experiment time**: seconds since the reactor joined the
  experiment, continuous across restarts ([design.md](design.md), "Time").
  `now()` returns it. It stands still during a run: like a run's effects
  (section 3.4), its time is one point, the start of the run.
* **One queue per script.** Timers, one-shots, delivered events and
  results of measurements of a script wait in one queue and run in the order of their times (ties: the
  order of declaration, then of scheduling). A handler is never
  interrupted; whatever becomes due during a run waits.
* **Timers coalesce, events do not.** An `every` timer that is late (the
  script was busy, the reactor was paused, the process was down) runs
  **once**; `info.missed` says how many due times were skipped, and the next
  due time is the next point of the `t0 + k·p` grid after now. A named
  event is a discrete fact: each one runs each subscribed handler once.
* **Late runs.** A one-shot or event whose time has passed runs as soon as
  the script is free. `info.scheduled` (or `info.time`) keeps the intended
  time, `now()` is the real one. Use `now()` for decisions about the
  present.
* **Inactive scripts receive nothing.** An event for an inactive
  script is dropped. At a deactivation the script's pending one-shots,
  queued events and measurements are dropped too, so a freshly activated script never sees
  anything stale.
* **Re-activation.** Timers start afresh (`every` handlers due at once).
  `info.dt` covers the inactive time, `info.missed` is 0, and `info.first` is
  true only if the handler has never run in this experiment.
* **Pause** (the device is faulted or absent, or the HAL is down): no new
  handler run starts; a run in progress finishes. Timers, one-shots,
  queued events and results of measurements are kept and experiment time goes on. When the pause ends,
  each due timer runs once (`info.missed`, `info.dt`), and due one-shots and
  events run, late.
* **Restart of the reactor process:** the timers, pending one-shots and
  queued events of the active scripts are part of the checkpoint (section
  6) and continue; what became due in the meantime runs once.
  Completions of timed actions that were in flight are **not** delivered
  after a restart (the HAL still stops the actions on time), and neither
  are the results of measurements.
* **Queue limit:** at most 1000 events wait per script; on overflow the
  oldest is dropped with a warning in the script's log.

### 3.4 A run's effects apply when it returns

A handler run is a transaction. Its **effects** are

* writes to device variables (raw outputs and the script's exports),
* changes to `persist` and `state`,
* one-shots scheduled with `on(after(..))`,
* `record()` rows,
* events from `emit` / `emit_after`,
* timed actions from `pump_run` / `pulse`,
* measurements started with `measure`,
* `hold` and `release` (section 3.6),
* `deactivate()`.

They take effect **together, when the handler returns normally**, in this
order: memory and variable writes (all outputs change in one step),
one-shots and events, records, then the timed actions in call order, then
the measurements, then a self-deactivation (no measurement is started in a
run that deactivates the script). A run that ends with an error (a
`throw`, the time limit, a deactivation in the middle) has **no effects at all**. Only log messages are written at once.

Consequences:

* Within a run, reading a variable the run has written returns the new
  value. Other scripts and the hardware see it only after the return.
* Writes are checked at the line of the write (section 4), so an error
  points at its cause, but the value reaches the hardware at the end.
* **A measurement comes after the run's writes**, wherever in the handler
  the call is: `hw.stir.level = 0.0;` and a `measure` in the same handler
  measure with the stirrer just switched off. (To let the liquid settle,
  `measure` in a later handler.)
* Something that must happen even though a step failed is done with
  `try`/`catch` and a normal return (the cycle restores the stirrer and
  stops pump 1 when its measurement fails), not by writing and then
  throwing.

### 3.5 Every event chain starts at a timer and is finite

A script must not depend on a chain of one-shots and events to keep itself
running. Links can be lost: a failed run consumes its event without a
retry, a full queue drops events, a restart of the reactor process loses
the completions of actions and the results of measurements in flight. Therefore something periodic
(`on(every(..))`) starts each chain, the chain ends, and the next tick
brings the script back to normal operation whatever happened to the
previous chain. The cycle starts at its 5 s tick; if pump 2's completion
is lost, the next cycle starts anyway once the expected end of the old one
has passed.

---

### 3.6 Conditions

A **condition** is an event that other scripts can hold, and whose owner is
told when nobody holds it any more. It coordinates scripts that don't know
each other. Here the stirrer pauses until everyone has measured:

```rhai
// stirring.rhai
condition("settled");                                    // top level
on(released("settled"), "handle_measured");              // top level

fn handle_settled(info)  { emit("settled"); }            // the stirrer has been off for 5 s
fn handle_measured(info) { hw.stir.level = stirring.level; }
```

```rhai
// density.rhai
on(event("stirring.settled"), "handle_settled");         // top level

fn handle_settled(info) {
    hold("stirring.settled", 10.0);                      // at most 10 s
    measure(#{ od: 4 }, "handle_od");
}
fn handle_od(info, result) {
    release("stirring.settled");
    // ...
}
```

* **Declaration.** `condition("name")` at the top level of the owner, with at
  least one `on(released("name"), ..)`; either without the other is a load
  error. Only the owner emits it (`emit` or `emit_after`), and only the owner
  can react to its release.
* **Release.** The condition is released once every handler subscribed to the
  event has run and no script holds it. If nobody holds it, that is at once.
* **`hold("<script>.<name>", seconds)`** is possible in a handler of that
  event. The deadline counts from the start of the run. It is always kept:
  then the hold is dropped, with a warning in the holder's log. While a
  script holds a condition, it can call `hold` in any of its handlers to set
  a new deadline. What the script is doing is not interrupted when a hold
  expires, and the script is not told.
* **`release("<script>.<name>")`** ends the script's hold early, in any
  handler. Without a hold it does nothing.
* A script has one hold per condition. `hold` and `release` are effects of
  the run (section 3.4): a handler that fails neither holds nor releases.
* A holder's deactivation ends its holds. The owner's deactivation ends the
  condition; its release is then not reported.
* Emitting a condition that has not been released yet is an error.
* A restart of the reactor process drops all holds, because what they were
  waiting for may be lost too; the condition is released at once.
* Holds run out during a pause as well.

## 4. Device variables

A reactor has one store of typed variables named `<namespace>.<name>`;
those of the device are `hw.<group>.<name>`.
Scripts read and write them directly, in handlers and in helper functions:

```rhai
let e = thermostat.target - hw.temp.ir;   // read
hw.heater.duty = 0.3;                     // write (the script must own "heater")
cycle.od = od;                         // write an export of the script itself
let led = cycle["fp1_led"];            // index form, for computed names
```

A local variable with the name of a namespace (`let hw = ..;`) shadows the
namespace in its scope. Give locals other names, or read the namespace
before the local is declared.

### 4.1 Namespaces

| Namespace | Content | Written by |
|---|---|---|
| `hw.heater`, `hw.stir`, `hw.uv`, `hw.laser`, `hw.led_a` … `hw.led_i`, `hw.led_v`, `hw.pump1` … `hw.pump4` | raw actuator resources | the owning script, or a manual-control session, or nobody |
| `hw.temp` | temperature sensors | the runtime |
| `hw.od` | OD curve constants and the last raw reading | the API (`cal_a`, `cal_b`), the runtime (`raw`) |
| `hw.id`, `hw.slot`, … | device information | the runtime |
| `<script>` | the exports and options of each attached script | that script (exports), the other scripts (writable exports), the API (options, writable exports) |
| `persist`, `state` | the running script's private memory (section 6) | the script |

Reserved names, not usable as script names: `hw`, `persist`, `state`, `info`,
`manual`, `runtime`, `hal`, `global`, `experiment`.

Every script can **read** every variable of the reactor: the sensors, the
raw outputs of other scripts (the thermostat reads `hw.pump1.rate`), and the
exports and options of the other attached scripts.

### 4.2 Raw variables

Raw variables hold the *desired* state of the hardware. The runtime keeps
the hardware matching them while their owner is healthy; the legacy
equivalents are given for orientation.

| Variable | Range, default | Recorded | Behaviour and legacy meaning |
|---|---|---|---|
| `hw.heater.duty` | [0, 1], 0 | yes | heater PWM duty (legacy `Heat.target`). Applied with a HAL time-to-live and refreshed while the owner is healthy, so a dead script cannot leave the heater on. The HAL's thermal interlock applies on top ([hal.md](hal.md), "Thermal interlock") |
| `hw.stir.level` | [0, 1], 0 | yes | stirrer level (legacy `Stir.target`). From standstill the HAL runs the legacy spin-up sequence. Use **0.5**, the legacy default |
| `hw.uv.level` | [0, 1], 0 | no | UV LED (legacy `UV.target`); applied with a time-to-live like the heater |
| `hw.laser.level` | [0, 1], 0 | no | the 650 nm laser outside measurements (legacy `LASER650.target`) |
| `hw.led_a.level` … `hw.led_i.level` | [0, 1], 0 | no | LEDs A to I (legacy `LEDA.target` …) |
| `hw.led_v.level` | [0, 1], 0 | no | virtual white LED (legacy `LEDV`): LED B gets `min(1, hw.led_b.level + hw.led_v.level × hw.led_v.scale)`, LED I gets `min(1, hw.led_i.level + hw.led_v.level)` |
| `hw.led_v.scale` | [0, 1], 0.4 | no | blue share of the virtual white LED (legacy `ScaleFactor`) |
| `hw.pump1.rate` … `hw.pump4.rate` | [−1, 1], 0 | yes | slow PWM (legacy `Pump1.target` with `PumpModulation`): every `period` seconds the pump runs for `abs(rate) × period` seconds, forward if positive, in reverse if negative. A *changed* rate or period restarts the period at once; 0 stops the pump; ±1 runs continuously |
| `hw.pump1.period` … `hw.pump4.period` | [10, 300] s, 63 | no | the PWM period (legacy: cycle time 60 s × 1.05) |

All are floats; an int is accepted and converted. The upper limits of
`hw.heater.duty`, `hw.stir.level` and the pump periods follow the HAL's safety
limits ([hal.md](hal.md), "Safety limits and actuator envelope"); the
values above are the defaults. Raw variables are saved in checkpoints and
re-applied after a restart of the reactor process and after a power loss
of the reactor board.

"Recorded" means `record: true`: the value is part of every sample record
(section 5). The differences between this table and what legacy logged are
listed in [looseends.md](looseends.md), "Control deviations from legacy".

### 4.3 Ownership

* `own(["heater", "pump1"])` names the resources a script controls. Owning
  a namespace means owning all its variables.
* Ownership is held **only while the script is active** and is exclusive
  among active scripts. A conflict refuses the *activation* with an error
  that names the owner. A manual-control session yields its resources to a
  script that is activated.
* When ownership of a namespace changes hands (activation, deactivation,
  end of the experiment), its output values go back to their defaults: an
  activated script starts from "everything off", and a deactivated
  script's outputs are switched off. A failed run changes nothing here. The configuration values
  (`hw.pumpN.period`, `hw.led_v.scale`) are kept.
* Writing a raw variable of a namespace the script does not own is an
  error.
* For each owner the runtime holds a HAL lease on its resources and renews
  it, together with the heater and UV time-to-live and the pump repeats,
  only while the script is healthy (section 7). The outputs of a script
  that hangs, or whose process dies, therefore go off by themselves
  ([hal.md](hal.md), "Leases and TTLs").

### 4.4 Sensors, calibration, device information

| Variable | Type | Recorded | Meaning |
|---|---|---|---|
| `hw.temp.internal` | float, °C | yes | thermometer on the reactor board |
| `hw.temp.external` | float, °C | yes | thermometer on the control board, one for all reactors (docs/hal.md 1.2); it says nothing about the reactor, the medium or the room, but the thermostat's MPC term uses it |
| `hw.temp.ir` | float, °C | yes | IR thermometer aimed at the culture; the temperature the thermostat regulates |
| `hw.temp.age` | float, s | no | seconds since the last good IR value |
| `hw.od.cal_a`, `hw.od.cal_b` | float, 0.226 / 1.833 | no | quadratic and linear coefficient of the OD curve (legacy `LASERa`, `LASERb`); written through the API only |
| `hw.od.raw` | float | no | the mean raw laser reading of the last OD measurement |
| `hw.id` | string | no | the device ID |
| `hw.slot` | string | no | `"M0"` … `"M7"`; changes if the reactor is moved to another port |
| `hw.led_version` | int | no | LED board version |
| `hw.boot_epoch` | int | no | counts the re-initialisations of the reactor's chips (power losses) |

All of these are read-only for scripts. The temperatures are refreshed
every 10 s by the runtime and by each measurement of the temperatures. Reading
`hw.temp.internal`, `hw.temp.external` or `hw.temp.ir` before its first successful
sample is a script error; a sensor that fails later keeps its last value
(check `hw.temp.age`, or measure the temperatures, which reports a missing
reading as `()`).

The OD zero is not a device variable: it is measured per experiment by the
`od_calibration` script and exported as `od_calibration.zero` (section 10).

### 4.5 Checked writes

Every write is checked when it is made and fails with an ordinary script
error that names the variable:

| Check | Example message |
|---|---|
| the variable exists | `unknown variable 'hw.temp.irr'` |
| the script may write it | `'hw.heater.duty' is not owned by this script (owner: none)`; `'cycle.mode' is an option and read-only for the script`; `'hw.temp.ir' is a sensor` |
| type | a float variable takes floats and ints, an int variable ints and integral floats; anything else is a type error |
| range and `choices` | `'hw.heater.duty' = 3: must be between 0 and 1` |
| finite | NaN and infinities are rejected |

Only numbers, bools and strings can be stored in device variables. Arrays
and maps belong in `persist` / `state`.

---

## 5. Native functions

Available in handlers and in the helpers they call. None of them waits.

### 5.1 Time and control

| Function | Returns | Notes |
|---|---|---|
| `now()` | float | experiment time at the start of this run, in seconds |
| `wall_now()` | int | wall-clock time at the start of this run, milliseconds since the Unix epoch; provisional while the clock is unconfirmed |
| `clock_confirmed()` | bool | whether the wall clock is trusted ([design.md](design.md), "Time") |
| `clamp(x, lo, hi)` | float | `x` limited to [`lo`, `hi`]; requires `lo` ≤ `hi` |
| `deactivate()` | `()` | the script switches itself off: after this run's effects have been applied, it is deactivated as if by the user |
| `emit(name)`, `emit(name, args..)`, `emit_after(d, name)`, `emit_after(d, name, args..)` | `()` | section 3.1 |
| `on(after(d), handler)`, `on(after(d), handler, args..)` | `()` | section 3.1 |
| `hold(condition, seconds)`, `release(condition)` | `()` | section 3.6 |

There is **no `sleep`**; calling it is an error that points to
`on(after(..))`. Rhai's `timestamp()` is not available either: scripts get
time only from `now()` and `wall_now()`.

### 5.2 Measurements

`measure(request, handler)` starts a measurement when the run returns
(section 3.4) and, when it has ended, calls the handler, a function of this
script with two parameters, `info` and the result:

```rhai
fn handle_settled(info) {
    measure(#{
        od: 4,
        temperatures: true,
        fp: #{ fp1: #{ led: "LEDB", bands: ["CLEAR", "nm510"], gain: 10 } },
    }, "handle_measured");
}

fn handle_measured(info, result) {
    if info.error != () { log_error("measurement failed: " + info.error); return; }
    let readings = result.od;                 // [61234.0, 61198.0, 61240.0, 61187.0]
    let t = result.temperatures.ir;           // 36.9
    let ratio = result.fp.fp1.emit[0];
}
```

The request has these parts, all optional, at least one:

| Part of the request | In the result | Meaning |
|---|---|---|
| `od: n` | `od`: array of float | `n` (1 to 16) raw laser readings, 0.25 s apart, each: laser at 0.5, band `CLEAR`, gain 1, 255 integration steps, all other lights off (the legacy `MeasureOD` protocol). Also sets `hw.od.raw` to their mean |
| `temperatures: true` | `temperatures`: `#{ internal, external, ir, ir_glitch }` | a fresh reading of the thermometers. A sensor that did not answer is `()`. `ir_glitch` is true when the HAL's glitch filter replaced an IR reading above 100 °C by the previous value. Also updates `hw.temp.*` |
| `fp: #{ name: #{ led, bands, gain, level }, .. }` | `fp.<name>`: `#{ base, emit }` | legacy `MeasureFP`, any number of them under names of your choice: `led` (`"LEDA"` … `"LEDI"`, `"LASER650"`) at `level` in [0, 1] (optional, default 0.1), `bands` = `[base, emit1]` or `[base, emit1, emit2]`, `gain`: the AS7341 gain index 0 to 10, 255 steps. `base` is the base count, `emit` the array of emission ratios `[e1/base, e2/base]` (raw counts if `base` is 0) |
| `spectra: #{ name: #{ bands, gain, steps, light }, .. }` | `spectra.<name>`: counts by band, `#{ nm510: 1234, CLEAR: 5678 }` | readings of the spectrometer. `bands`: array of `"nm410"`, `"nm440"`, `"nm470"`, `"nm510"`, `"nm550"`, `"nm583"`, `"nm620"`, `"nm670"`, `"CLEAR"`, `"NIR"`, `"DARK"`; `steps`: integration steps, up to 255. `light` (optional) maps outputs to levels, `#{ LEDD: 0.1 }`: all other lights are switched off for the reading and restored afterwards. Without it, whatever light is on stays on |

* **Order.** The parts are measured one after the other, always in the
  order of the table (OD, temperatures, FP as in legacy; FP and spectra by
  name), however the request is written.
* **Failures.** A part that fails is `()` in the result, the others are
  still measured, and `info.error` says what failed
  (`"od: HAL ..; fp1: .."`). A wrong request (an unknown key, a value out of
  range, a handler that does not exist) is an error at the call.
* **Exactly one result** arrives for each measurement, except that
  * a new `measure` for the **same handler** replaces the previous one,
    whose result is dropped (also if it is already waiting). Measurements
    for different handlers are independent, and may overlap;
  * a deactivation drops it;
  * a restart of the reactor process loses it. Guard against that as in
    section 9.5.
* During a pause the result waits; a measurement interrupted by a fault
  or a restart of the HAL ends with an error.
* The script's other handlers run while it measures.

Each reading is an atomic operation of the HAL
([hal.md](hal.md), "Atomic measurements"): a measurement with its own
illumination never sees another script's light, and no script needs to own
the laser or an LED to measure with it. An OD measurement of 4 readings
takes about 4 s.

OD is not computed by the runtime. The legacy formula lives in the scripts
(`cycle`, per reading): `r = log10(zero / raw)`, `od = b·r + a·r²` with
`a = hw.od.cal_a`, `b = hw.od.cal_b` and `zero = od_calibration.zero`; a raw
reading of at most 0.001 gives OD 0.

### 5.3 Timed actions: `pump_run` and `pulse`

```rhai
pump_run("pump2", 5.7, #{ dir: 1, done: "pumpout_done" });  // pump 2 for 5.7 s
pulse("led_d", 0.1, 12.0);                                   // LED D at 0.1 for 12 s
pulse("uv", 1.0, 30.0, #{ done: "dose_done" });
on(event("cycle.pumpout_done"), "handle_pumpout_done");      // (top level)
```

| Function | Notes |
|---|---|
| `pump_run(ns, seconds)`, `pump_run(ns, seconds, opts)` | `ns`: `"pump1"` … `"pump4"`. `opts`: `dir` (1 forward, the default; −1 reverse), `done` (event name), `args` (array: the event's arguments) |
| `pulse(ns, level, seconds)`, `pulse(ns, level, seconds, opts)` | `ns`: `"led_a"` … `"led_i"`, `"uv"`, `"laser"` (not `led_v`, `stir`, `heater`). `level` in (0, 1]. `opts`: `done`, `args` |

The HAL switches the resource on and, at the deadline, off again. The
duration therefore does not depend on the script, the runtime or any
communication delay, and the resource goes off even if the script or the
whole reactor process dies in the meantime. This is what replaces
"switch on, sleep, switch off".

* The script must own `ns`. `0 < seconds ≤ 86 400`; the HAL's own limits
  apply on top (a pump run at most 300 s, a pulse at most 3600 s).
* The resource's `hw.pumpN.rate` or `<ns>.level` must be 0, in the store and
  in this run's writes: otherwise the slow PWM or the output level would
  fight the action. It stays 0 while the action runs.
* The action starts **when the run returns** (section 3.4), in call order.
  A failed run starts nothing.
* A new action on the same resource replaces the running one.
* `done: "x"`: when the action ends, **for whatever reason**, the event
  `<script>.x` occurs, with `info.time` = the time the HAL stopped it.
* An action that ends early (the HAL stopped it, the lease was lost, the
  device faulted or was removed, the HAL restarted) is a warning in the
  script's log, e.g. `pump2 ended early (fault) after 2.1 s of 5.7 s`. One
  that the HAL rejects is an error there, and its `done` event occurs at
  once. Either way the chain continues. Being replaced by the script's own
  next action is not a warning.
* No `done` event comes when the script was deactivated in the meantime
  (the HAL stops the action because the lease is released), nor after a
  restart of the reactor process. Hence the rule of section 3.5.
* Actions are never repeated automatically: a dose is given once.

### 5.4 Recording and logging

| Function | Notes |
|---|---|
| `record(map)` | adds one sample record with the keys `<script>.<key>`. Keys are identifiers; values are finite numbers, bools or strings. Written when the run returns successfully |
| `log(msg)` | a line in the reactor process's log |
| `log_warn(msg)`, `log_error(msg)` | the same, and a `script_log` event in the experiment's records. Not transactional: written at once, also by a run that fails afterwards |
| `print(x)`, `debug(x)` | like `log` |

Pass a string to `log`: `log(x)` with a *number* is Rhai's logarithm.
`log*` are also allowed at the top level (without the event record).

**Recording.** A script's data reaches the experiment's records in two
ways:

* **Variables with `record: true`.** After every successful handler run of
  any script the runtime writes one sample with the current values of
  *all* recorded variables of the reactor (the temperatures, the recorded
  raw outputs, recorded exports and options). Use it for values that have
  a meaning at any time: a set-point, a status, a controller output.
* **`record(#{..})` rows.** One row per call, with exactly the keys given.
  Use it for the results of one step that belong together: the cycle
  writes one row per cycle with the OD, the set-point, the pump rates and
  the fluorescence values.

Both end up in the same sample stream, the history plots of the web UI and
the CSV export ([design.md](design.md), "Experiments and data").

---

## 6. Private memory: persist and state

A script has three kinds of data. Choosing the right one for each value is
most of the design of a script.

| | Exports and options | `persist.x` | `state.x` |
|---|---|---|---|
| Visible to | everyone: UI, `chibioctl`, other scripts | the script only (readable through the API for debugging) | the script only (likewise) |
| Declared by | `export(..)`, `option(..)` with metadata | `persist.x = default;` at the top level | `state.x = default;` at the top level |
| Types | float, int, bool, string | those, plus arrays and maps of plain data | the same |
| Written by | the script (exports), the API (options, writable exports) | the script | the script |
| Recorded | if `record: true` | no | no |
| At a deactivation (user, self, end of the experiment) | kept; exports with `persist: false` go back to their default | **kept** | **reset to the defaults** |
| After a restart of the reactor process | restored from the checkpoint; variables with `persist: false` start at their default | restored | restored if the script was active, otherwise at the defaults |
| In a new experiment | defaults | defaults | defaults |
| Typical use | set-points, user parameters, results, status | controller integrals, histories, counters, anything that must survive switching the controller off and on | bookkeeping of the current activation: the step of a sequence, the start time of a cycle, "warning already given" |

In short: what others should see is an export; what the user sets is an
option; what the controller must remember for the whole experiment is
`persist`; what describes "where am I right now" is `state`. A value that
the script computes and that should also be shown or plotted is kept in
`persist` or `state` *and* copied to an export when it changes.

`state` is not lost at a restart of the reactor process: the scripts that
were active continue where the last checkpoint left them. It is lost at
every deactivation, by design, so that an activation always starts a
sequence from its beginning.

### 6.1 Rules for `persist` and `state`

* **Declaration.** Assigning `persist.x = <default>` or `state.x =
  <default>` at the top level declares the field. After loading only
  declared fields exist; reading or writing another one is an error that
  lists the declared names (`persist.integal is not declared (declared:
  integral, last_target)`).
* **Types.** A field keeps the type of its default: int, float, bool,
  string, array or map. Ints and floats convert into each other, except
  that an int field takes only integral floats (declare `0.0` for a
  float). Arrays and maps may contain numbers, bools, strings, `()` and
  further arrays and maps; their contents are not type-checked. Function
  pointers and other objects are rejected, as are NaN and infinities.
* **In-place mutation works:** `state.count += 1`,
  `persist.history.push(x)`, `state.m.x = 3`.
* **Transactions.** A handler works on a copy. When the run returns
  normally the copy becomes the committed memory; when it fails or is
  stopped the copy is discarded. The handler then runs again from the top
  at its next event, with the memory as it was.
* **Size.** The committed memory of a script (both maps together,
  serialised) may not exceed 256 KiB; a run that would exceed it fails.
  Keep histories bounded (`if h.len() > 10 { h.remove(0); }`).

### 6.2 Checkpoints

The runtime saves, per reactor, in one checkpoint:

* the set of active scripts;
* each script's committed `persist` and `state`;
* the timers, pending one-shots and queued events of the active scripts,
  and when each handler last ran (for `info.dt` and `info.first`);
* the values of all variables with `persist: true`: options, exports, the
  raw outputs and their configuration, the OD curve constants.

Every completed handler run marks the checkpoint as changed. A changed
checkpoint is written with the next periodic commit of the experiment's
records (every 60 s), and at once at a join, at the end of the experiment,
at a resume and at a clean shutdown. A checkpoint always holds committed
memory, never the working copy of a run in progress.

After a crash of the reactor process a script therefore continues from a
state that is up to a minute old; after a power loss of the controller it
can be older ([design.md](design.md), "Experiments and data", for when
commits become durable). A script must tolerate being set back: it
re-reads the present from the hardware and the store instead of trusting a
remembered output, and the "chains start at a timer" rule (section 3.5)
covers lost steps.

When a script is loaded with saved memory, the top level runs first
(declaring the fields with their defaults), then the saved values
overwrite them. A saved field that is no longer declared, or whose type no
longer fits, is dropped with a `state_field_dropped` event; a newly
declared field keeps its default. This only matters during development:
the software is not upgraded during an experiment.

---

## 7. Limits and failures

| Limit | Value |
|---|---|
| Script, variable, field, event and record-key names | `[a-z][a-z0-9_]{0,31}` |
| `every(p)` | `p` ≥ 1.0 s |
| `emit_after(d, ..)` | 0 ≤ `d` ≤ 86 400 s |
| `hold` | (0, 86 400] s |
| `pump_run` / `pulse` duration | (0, 86 400] s; HAL: pump run ≤ 300 s, pulse ≤ 3600 s |
| OD readings of one measurement | 1 to 16 |
| Events, timed actions and measurements issued by one run | 100 |
| Events waiting in a script's queue | 1000 (the oldest is dropped) |
| Rhai operations of one handler run | 1 000 000 |
| Call depth | 32 |
| String length | 65 536 characters |
| Array / map size | 10 000 elements |
| `persist` + `state`, serialised | 256 KiB |
| Arguments of an event or one-shot | 4; 16 KiB serialised |
| Duration of a handler run | 10 s |
| Script thread without progress | 30 s |

**A failed run.** Any error in a handler (a Rhai error, a `throw`, a
rejected write) and a run over its limit of time or operations end that run
and discard its effects. The runtime writes a `script_error` event with the
handler, the message and the line, and raises an alert that the UI shows.
The event that triggered the run is consumed.

**A failure is only a diagnostic.** There is no permanent failed state. The
script's status carries a "last run failed" indication with the message
(`last_error`); the next successful run clears it. The script stays active
through failures: its handlers keep being invoked at their next timers and
events, even if every run fails, and its ownership, outputs, `state`,
`persist` and timers are neither released nor reset because of a failure
(outputs keep the values of the last run that succeeded). Failures do not
count and do not survive a restart. Other scripts are not affected, and
a script that depends on one whose last run failed (`needs`) is not
affected either: a script is a dependency as long as it is active. A script
that wants a permanent failed state implements it itself (an option or an
export it checks, and `deactivate()`); the runtime may later give scripts
more power over their own activation.

**A wedged script.** A script thread that makes no progress for 30 s (in a
run that hangs in a native call, or late for a timer) is *wedged*. Its
outputs are no longer renewed by the adapters (as if its owner were
unhealthy: the HAL's lease and TTL make them safe). A wedged script cannot
be recovered in this process (a thread cannot be killed), so the reactor
process restarts itself, committing its transactions first:

1. the failure is reported (`script_error`, alert; the message says the
   script is wedged);
2. the process **saves**: the records and events, and a forced checkpoint
   (the active set, each script's last committed `state` and `persist`,
   timers, variables); the wedged run's own effects are discarded as for any
   failed run. The save does not wait for the wedged thread; every step that
   might need a lock it holds runs with a bound (10 s for the lifecycle
   lock, 20 s in all). Past it the process logs and leaves anyway: the run
   then resumes from the previous checkpoint;
3. the leases are released (outputs go safe; the HAL's TTL and lease cover
   whatever this misses) and the process exits with code 70;
4. the supervisor respawns it with its usual back-off, and the reactor
   resumes from the checkpoint like after any restart (section 8, item 7):
   the scripts that were active are activated again without the activation
   check, their outputs are re-applied, and what became due runs once.

Nothing else follows from a wedge: no script is left failed, inactive or
released because of it. A panic in the runtime itself (outside the native
functions, whose panics are script errors) ends the run, not the thread: it
is a failed run.

**What cannot be caught.** A stop (deactivation) and the limits of time and
operations terminate the run; `try`/`catch` does not catch them (the run
then counts as failed, except after a deactivation).

**Deactivation while a handler runs.** Every further runtime call fails, and
the run has no effects, even if it reaches its end.

**Safety does not depend on scripts.** The limits that protect the
hardware and the culture are enforced below the scripts: the set-point cap
(section 2.1), the ranges of the raw variables, the lease and time-to-live
renewal tied to the script's health (section 4.3), and in the HAL the
thermal interlock, the actuator envelope and the watchdog
([hal.md](hal.md); [design.md](design.md), "Safety"). A script that is
wrong can ruin an experiment; it cannot overheat a reactor.

Notes on Rhai as configured here:

* `export` (a Rhai keyword) and `default` (a reserved word) work as shown
  in this document. Other words that Rhai reserves (`go`, `match`, `case`,
  `new`, `var`, `null`, …) can be used as variable names and map keys, but
  not as function names. Keywords such as `switch` and `if` cannot be
  unquoted map keys.
* Scripts cannot access files, the network or a clock other than through
  the functions of section 5. A panic in a native function is caught and
  becomes a script error.
* Rhai limits the nesting depth of expressions and statements; keep
  handlers shallow.

---

## 8. Lifecycle as seen from a script

```mermaid
stateDiagram-v2
    [*] --> inactive: reactor joins the experiment
    inactive --> idle: activate
    idle --> in_handler: timer, event or result due
    in_handler --> idle: run returns
    idle --> inactive: deactivate
    in_handler --> inactive: deactivate
    in_handler --> idle: run fails (error, limit): diagnostic "last run failed"
    inactive --> [*]: experiment ends
```

The states are those the status API reports (`loaded` before the join,
then `inactive`, `idle`, `in_handler`). Whether the last run failed is not a
state but an indication next to it (`last_error`, set by a failed run,
cleared by the next successful one or by an activation).

1. **Join.** Once per experiment and reactor: the configuration is
   validated, the sources are stored with the experiment, each top level
   runs, the exports and options are declared in the store. Every script
   is inactive. Experiment time runs from here.
2. **Setting options.** Options and writable exports can be written at any
   time from the join on, also while the script is inactive. A script
   reads its options when it uses them, so a change takes effect at the
   next handler run.
3. **Activation.**
   * If the script declares `on(activate, "handler")`, that handler runs
     first as the **activation check**. It may only read: variables,
     `now()`, `wall_now()`, `clock_confirmed()`. Hardware calls, writes,
     `emit`, `on` and changes to `persist` / `state` are errors. If it
     throws, the activation is refused with the thrown message and nothing
     changes. `cycle` uses it to refuse to run before the OD calibration.
   * Then ownership is taken (an error names the script that holds a
     resource; a manual session yields). The owned outputs start at their
     defaults.
   * Then the timers start: every `every` handler is due at once,
     top-level `after` one-shots after their delay. A
     `script_activated` event is written.
   * Activation is possible only while the reactor is joined and not
     paused. Activating an active script does nothing.
4. **Running.** Handlers run as their timers and events become due.
5. **Pause.** While the device is faulted or absent, or the HAL is down,
   no handler starts. Memory, timers and queued events are kept; on
   recovery due handlers run once (section 3.3). The outputs are
   re-applied by the runtime.
6. **Deactivation**, by the user (one script, or all scripts of the
   reactor at once), by the script itself (`deactivate()`), or at
   the end of the experiment: a running handler is stopped without
   effects (after `deactivate()` the run's effects are applied first),
   one-shots, queued events and the completions of running timed actions
   are dropped, the resources are released and go to their defaults,
   `state` and the `persist: false` exports are reset. `persist` and the
   other exports are kept. A `script_deactivated` event records who did it
   (`user`, `self`, `experiment_end`). Deactivation is accepted
   in every state of a joined reactor, also while paused.
7. **Restart of the reactor process** (crash, update between experiments,
   reboot): the scripts are loaded again, memory and variables are
   restored from the checkpoint, and the scripts that were active are
   activated again **without** the activation check. Their outputs are
   re-applied, their timers continue, and what became due during the
   downtime runs once, with `info.dt` covering the downtime
   (`info.dt_reliable` says whether that is known). A script whose resources
   are meanwhile held by another script stays inactive.

---

## 9. How to write a script

The standard scripts are the models: read
[`scripts/std/thermostat.rhai`](../scripts/std/thermostat.rhai) for a
single periodic controller and
[`scripts/std/cycle.rhai`](../scripts/std/cycle.rhai) for a sequence with
waits. The rules below are the ones they follow.

### 9.1 Layout of a script file

1. A header comment: what the script does and which legacy function it
   ports (with the `app.py` line range), what it owns and needs, its
   options, exports, events and private memory, the legacy quirks it
   keeps, and its **intended deviations from legacy**, each with its
   reason.
2. `describe`, `needs`, `own`.
3. The options and exports, each with `label` and `group`, a `unit` where
   there is one, `min` / `max` for every number the user can set, and
   `choices` for every string option.
4. Constants, then the `on(..)` registrations.
5. The `persist` and `state` declarations, each with a comment saying what
   the field means and what its default stands for.
6. Helper functions, then the handlers in the order in which they run.

### 9.2 Inline the logic

Write the logic of a handler in the handler, top to bottom, in the order
in which it happens. A reader should be able to follow one control step
without jumping between functions and without reconstructing what a
record of twenty fields contains at each point.

* Use a helper function only where one is needed: for code that is called
  from several places (`restore_stir()` in the cycle is called from the
  normal path and from the error path), or to keep a loop body shallow.
* Give helpers **plain parameters** (`fn fp_request(k)`,
  `fn od_of_readings(readings)`), not a map that bundles the inputs, and
  let them read options and memory directly where that is clearer than
  passing them.
* Do not split a controller into "collect inputs into a map", "pure step",
  "write outputs from a map". The indirection hides which legacy line a
  statement corresponds to.

`cycle.rhai`'s `regulate_od` and `zigzag_step` still take map arguments
(the characterisation tests call them that way); changing this is listed
in [todos.md](todos.md).

### 9.3 Comment each block, and cite legacy

Every block of a handler gets a comment that says what it does. For
control logic the comment also names the legacy code it mirrors (function
and `app.py` line range on `legacy`) and says what was adapted. Code that
has no legacy counterpart says so ("new in the rewrite"). This makes a
port reviewable line by line, which is how deviations are found.

`thermostat.rhai` is the model:

```rhai
    // PI step with the +-2 deg C band: I gain 0.0005 per s, P gain 0.25
    // inside the band and 0.5 outside. Legacy, app.py:869-876.
    let e = target - ir;
    let integral = persist.integral;
    let p = 0.0;
    if e.abs() < 2.0 {
        integral += 0.0005 * PERIOD * e;
        p = 0.25 * e;
    } else {
        p = 0.5 * e;
    }

    // Integral reset on a set-point jump > 2 deg C, else clamp to [0, 1].
    // Legacy, app.py:878-883 (last_target starts at -1: reset on the first run).
    if (target - persist.last_target).abs() > 2.0 {
        integral = 0.0;
    } else if integral < 0.0 {
        integral = 0.0;
    } else if integral > 1.0 {
        integral = 1.0;
    }
    persist.integral = integral;
    persist.last_target = target;

    // Duty = P + I + MPC clamped to [0, 1]. Legacy, app.py:887-903 (the
    // heater's on/off flag follows from duty > 0 in the HAL).
    hw.heater.duty = clamp(p + integral + mpc, 0.0, 1.0);
```

### 9.4 Scripts cannot sleep: continuation-passing style

Legacy code is full of `time.sleep`: switch the stirrer off, sleep 5 s,
measure, set the pumps, sleep for the pump's on-time, switch the stirrer
on. A script cannot do that: there is no `sleep`, a measurement returns
nothing at the call, and a handler's writes take effect only when it
returns.

A sequence with waits is therefore written in **continuation-passing
style**: each step is a handler that does its work and then names what
continues the sequence, either

* a one-shot, `on(after(delay), "handle_next")`, for a plain wait;
* a measurement, `measure(request, "handle_next")`; or
* an event: the completion of a timed action it starts (`done: "x"`), or a
  named event of another script.

Then it returns. Between steps the script is idle; it holds no thread
hostage and other events can be handled.

The measurement cycle is the worked example. Legacy `runExperiment`
(app.py:2152-2293) is, in outline:

```
stirrer off; sleep 5 s; measure OD, temperatures, FP; RegulateOD (pump rates);
light on; sleep pump 2's on-time + 0.5 s; stirrer on; sleep until 60 s are over
```

`cycle.rhai` turns this into six handlers. Abridged (the complete code is
in the script):

```rhai
on(every(TICK_S), "handle_tick");                         // the chain starts at a timer
on(event("cycle.pumpout_done"), "handle_pumpout_done");   // pump 2's completion

// Step 0, every 5 s: is a cycle due, and may it start?
fn handle_tick(info) {
    let t = now();
    if state.start_t >= 0.0 && t - state.start_t < PERIOD - TICK_S / 2.0 { return; }
    if t < state.cycle_ended { return; }       // the previous cycle is still running
    // (also: mixed for min_mix_s since the last pump-out; the delay is logged once)
    start_cycle(t);
}

// Step 1: stirrer off. The write applies when this handler returns, so the
// settling time cannot be waited for here: continue in 5 s.
fn start_cycle(t) {
    hw.stir.level = 0.0;
    state.started = persist.cycles + 1;        // this cycle's number
    state.start_t = t;
    state.measuring = false;
    state.cycle_ended = t + SETTLE_S + MEASURE_MAX_S + END_SLACK_S;
    emit("started");
    on(after(SETTLE_S), "handle_settled");
}

// Step 2: measure.
fn handle_settled(info) {
    // ... the enabled FP channels -> fp ...
    measure(#{ od: 4, temperatures: true, fp: fp }, "handle_measured");
    state.measuring = true;
}

// Step 3: regulate, apply the outputs, start the pump-out.
fn handle_measured(info, result) {
    if !state.measuring { return; }            // the measurement of a cycle that was given up
    state.measuring = false;
    // ... on info.error: pump 1 off, stirrer on, the cycle has ended ...
    let n = state.started;
    let od = od_of_readings(result.od);
    // ... FP exports, regulation -> p1, p2 ...
    hw.pump1.rate = p1;
    cycle.od = od;
    cycle.cycles = n;
    persist.cycles = n;
    emit("measured");
    let t2 = hw.pump2.period * p2.abs();
    if t2 > 0.0 {
        pump_run("pump2", t2, #{ dir: dir, done: "pumpout_done" });  // timed by the HAL
        state.cycle_ended = now() + t2 + 0.5 + END_SLACK_S;
    } else {
        on(after(0.5), "handle_pumped_out");   // nothing to pump: the same path, by timer
        state.cycle_ended = now() + 0.5 + END_SLACK_S;
    }
}

// Step 4: pump 2 has stopped. Legacy waits another 0.5 s before stirring.
fn handle_pumpout_done(info) {
    on(after(0.5), "handle_pumped_out");
}

// Step 5: stirrer back on; the cycle has ended.
fn handle_pumped_out(info) {
    emit("pumped_out");
    if state.started == persist.cycles {       // not while a newer cycle is settling
        restore_stir();
        state.mixed_since = now();
        state.cycle_ended = 0.0;
    }
}
```

```mermaid
sequenceDiagram
    participant R as Runtime
    participant C as cycle
    participant H as HAL
    participant O as Other scripts
    R->>C: handle_tick, every 5 s
    Note over C: due, previous cycle ended, mixed long enough
    C->>H: stirrer off
    C-->>O: cycle.started
    Note over C: one-shot after 5 s, liquid settles
    R->>C: handle_settled
    C->>H: OD, temperatures, FP measurements
    H-->>C: handle_measured, the result
    Note over C: regulation, record row
    C->>H: hw.pump1.rate, pump_run pump2
    C-->>O: cycle.measured
    Note over H: pump 2 runs, timed by the HAL
    H-->>C: cycle.pumpout_done
    Note over C: one-shot after 0.5 s
    R->>C: handle_pumped_out
    C-->>O: cycle.pumped_out
    C->>H: stirrer on
    Note over C: mixing until the next cycle starts
```

What the example shows:

* **Each handler is one step**, and its last statements say what comes
  next. Reading the handlers in order reads the sequence.
* **A measurement is a step boundary**, like a wait: the handler that
  starts it ends, another one gets the result.
* **The data for the next step travels in `state`.** `start_cycle` stores
  the cycle's number and start time; `handle_measured` reads them. Local
  variables do not survive a handler. (A value only the next step needs can
  also be passed as an argument of the one-shot or event, section 3.1.) What
  must
  outlive the activation (the cycle counter, the integrators) is in
  `persist`.
* **A timed action replaces a sleep.** Legacy slept for pump 2's on-time;
  here the HAL times the pump and reports its end. The script neither
  waits nor guesses the end, and the dose is exact even if the script is
  busy or dies.
* **The chain starts at a timer.** `handle_tick` is the only entry point.
  Nothing in steps 1 to 5 is needed to get the next cycle going.

### 9.5 Guard against stale and lost continuations

Between two steps anything can happen: the reactor is paused for a minute,
the process restarts, a step fails. The runtime removes the simplest case
itself: at a **deactivation** all pending one-shots, queued events and
measurements are dropped and `state` is reset, so a re-activated script starts clean and no
old continuation arrives. The remaining cases are the script's:

| Case | Guard used by the standard scripts |
|---|---|
| A continuation arrives late (after a pause or a restart) and the script has moved on | number the sequence in `state` and check it: `handle_pumped_out` restores the stirrer only if `state.started == persist.cycles`, i.e. no newer cycle has started settling. A cycle that was interrupted keeps its number, so `handle_settled` checks the time instead: it returns if the latest cycle started less than `SETTLE_S` ago |
| A continuation never arrives (a step failed, a completion or a result was lost in a restart) | record in `state` when the sequence is expected to be over (`state.cycle_ended`, with a bound on each step plus slack) and let the periodic tick start over once that time has passed |
| The result of a measurement arrives after the sequence was given up | a flag in `state` that the measurement is wanted (`state.measuring`), checked by its handler |
| A step fails half-way | check `info.error` of a measurement, catch what else can fail, put the outputs into a sane state, mark the sequence as ended and return normally, so that these writes apply |
| The first tick after a pause carries an old due time | decide on `now()`, not `info.time` (`handle_tick`) |
| The time since the last step is unknown or huge (`!info.dt_reliable`, `info.missed`, a long `info.dt`) | skip what depends on it: the cycle leaves pump 1 at 0 and skips the growth-rate update when the time since the previous cycle is unknown or above three periods |
| An event from another script arrives when its data has moved on | compare a counter the emitter exports (`cycle.cycles`) |
| Re-entry: the tick comes while a sequence runs | a flag or phase in `state` (`state.busy` in `od_calibration`) |

### 9.6 Timed actions instead of sleeps

Whenever the *length* of something physical matters (a pump dose, a light
pulse, a UV dose), use `pump_run` or `pulse`, not "on, one-shot, off":

* the HAL's timing is precise and independent of the script;
* the output goes off even if the script fails in between;
* with `done` the script learns when it ended, early or not.

`c1` gives its LED shares as two pulses per cycle and needs no completion;
`c5` and `c6` give a UV dose and reset their status export in the handler
of `dose_done`. A one-shot is right for waits that are not an output being
on: settling, the 0.5 s before stirring, the light's time limit.

For a continuous but duty-cycled pump (the medium inflow), `hw.pumpN.rate`
with its slow PWM is the tool, as in legacy. Remember that a timed action
needs the rate to be 0.

### 9.7 Keep legacy quirks

Control loops and device handling stay close to the legacy code, including
logic that looks odd: thresholds, magic constants, the order of steps, an
off-by-one in a history window. Such quirks very often fix a real problem
of the hardware or the biology that is not written down anywhere.

* "Close" means: given similar behaviour of the culture, the script and
  legacy produce the same control output, within measurement noise and
  timing imprecision. The structure of the code may differ; it has to
  (section 9.4).
* Keep the quirk and say so in a comment (`cycle.rhai` lists its kept
  quirks in the header: no pumping in the first cycles, the flush every
  fifth cycle, the `pastpumping` window that leaves out the newest
  record).
* Do not add checks, filters or special cases of your own without a
  reason of that kind. Extra robustness that changes the control output
  is a deviation.
* A deviation that is necessary (a legacy crash, a consequence of the
  event model, a decision of the user) is listed in the script's header
  with its reason.
* An idea for *improving* legacy logic goes to [todos.md](todos.md), not
  into the script. A difference found later goes to
  [looseends.md](looseends.md) until it is decided.

### 9.8 Other practical rules

**Ownership and `needs`**

* Own exactly the resources the script drives. Reading needs no
  ownership, and measurements need none either.
* Declare `needs` for every script whose variables or events are used.
* Two scripts that own the same resource cannot be active together.
  Decide which scripts are alternatives (the custom programs `c2` to `c6`
  all own `uv`; `light` and `c1` both own LED D and F) and which take
  turns with a `needs` relation (`od_calibration` and `cycle` on the
  stirrer).
* A precondition for running belongs in an activation check with a
  message the user can act on, not in a handler that fails later.

**Failing versus alerting**

* Let a run fail (throw, or do not catch) when the step cannot be
  completed and repeating it at the next event is right. The script stays
  active and the failure is shown to the user (alert, "last run failed");
  a script that cannot work and should stop trying says so with
  `log_error` and `deactivate()`.
* Catch, clean up and return normally when the hardware must be left in a
  defined state (`cycle` after a failed measurement), and report with
  `log_error`.
* Use `log_warn` for conditions the user should know about while the
  script keeps working, and log them **once**, not on every tick: keep a
  flag in `state` (`state.delay_warned`, `state.zero_bad`,
  `state.faults == 1` in the thermostat). The flag resets with the
  activation.
* A condition the user must see continuously is an export (`message`,
  `status` in `od_calibration`), since the UI shows variables, not logs.
* Unknown option values cannot occur when `choices` is declared; do not
  re-validate what the store enforces.

**Units and names**

* Times are seconds, experiment time (`now()`); put `_s` in the
  name of a duration option (`min_mix_s`, `interval_s`) and declare
  `unit: "s"`. Temperatures are °C. Levels and duties are 0 to 1. A pump
  rate is the fraction of its period, signed.
* Options and exports are named for what they are, in snake case, without
  the script's name (`cycle.od_target`, not `cycle.cycle_od_target`).
  Groups of related variables share a prefix (`fp1_led`, `fp1_gain`).
* An export that only reports status or progress gets `persist: false`,
  so that it does not show an old value while the script is off.
* Constants that legacy hard-codes stay constants (`const PERIOD = 30.0`),
  with the legacy name in a comment. Make an option only of what legacy
  let the user set, or of what a decision asked for.

**Recording**

* `record: true` for set-points and status values that should appear in
  every sample; `record()` for one row per step with the step's results.
* Record what the analysis of an experiment needs, including the
  controller's outputs (the cycle records the pump rates, the custom
  programs their integrals).
* Temperatures are recorded by the runtime; scripts do not record them.

**Robustness**

* Read options when they are used, never cache them in memory: the user
  may change them at any time.
* Keep handlers short: they compute, and start what takes time.
* Bound every array in `persist` / `state`.
* Use 0.5 for the stirrer and keep to the legacy values and sequences for
  all actuators.

---

## 10. The standard scripts

The library is [`scripts/std/`](../scripts/std/). Three scripts are marked
`standard` and are preselected for a new reactor: `thermostat`,
`od_calibration` and `cycle`. `light` and the scripts under
[`scripts/std/custom/`](../scripts/std/custom/) are optional additions.
`scripts/std/custom/` holds the ports of the legacy "custom programs" C1
to C6 (`CustomProgram`), one script each; it is also the natural place for
a lab's own programs, which are attached like any other library script.

Each script's header is its detailed documentation. Differences from
legacy that have no documented reason yet are not repeated here; they are
in [looseends.md](looseends.md), "Control deviations from legacy".

### 10.1 How the scripts work together

```mermaid
flowchart LR
    TH[thermostat]
    OC[od_calibration]
    CY[cycle]
    LI[light]
    CA["c1, c2, c3, c4"]
    CB["c5, c6"]
    TH -- "variable thermostat.thermalized" --> OC
    OC -- "variables od_calibration.zero and calibrated" --> CY
    CY -- "variable hw.pump1.rate" --> TH
    CY -- "events cycle.started and cycle.measured" --> LI
    CY -- "event cycle.measured" --> CA
    CY -- "event cycle.pumped_out" --> CB
```

| Script | Owns | Needs | Runs on | Emits |
|---|---|---|---|---|
| `thermostat` | `heater` | | `every(30)` | |
| `od_calibration` | `stir` | | `every(5)`, a one-shot per measurement | `od_calibration.settled` |
| `cycle` | `stir`, `pump1`, `pump2` | `od_calibration` | `every(5)`, one-shots, its own `cycle.pumpout_done` | `cycle.started`, `cycle.measured`, `cycle.pumped_out` |
| `light` | `led_a` … `led_g`, `laser` | `cycle` | `cycle.measured`, `cycle.started`, `every(2)` | |
| `c1` | `led_d`, `led_f` | `cycle` | `cycle.measured` | |
| `c2`, `c3`, `c4` | `uv` | `cycle` | `cycle.measured` | |
| `c5`, `c6` | `uv` | `cycle` | `cycle.pumped_out`, their own `dose_done` | |

A normal experiment: the user sets `thermostat.target` and activates
`thermostat`; fills the vial with medium and activates `od_calibration`,
which waits for the temperature, measures the zero and switches itself
off; inoculates and activates `cycle`. `od_calibration` and `cycle` share
the stirrer and are never active together.

### 10.2 `thermostat`

Keeps the culture at `thermostat.target` with the heater. Port of legacy
`Thermostat()` (app.py:839-915): a PI controller with a feed-forward term
for the cooling by incoming medium, every 30 s.

| Variable | Kind | Default | Meaning |
|---|---|---|---|
| `target` | export, writable, recorded, role `temperature_setpoint` | 37 °C (clamped to the HAL's cap) | the set-point, 0 to 50 °C |
| `thermalized` | export, `persist: false` | false | the temperature has been at the target for the hold time |

Each run reads the temperatures (`measure`), and when the reading arrives: MPC term `2.5 × (IR − external) ×
hw.pump1.rate` (0 while the external reading is 0); P gain 0.25 within ±2 °C
of the target and 0.5 outside; I gain 0.0005 per second, accumulated only
within the band, reset on a set-point jump above 2 °C and clamped to
[0, 1]; duty = P + I + MPC clamped to [0, 1]. Private memory: `persist`
holds the integral and the last target; `state` the bookkeeping of the IR
readings and of `thermalized`.

`thermalized` is true once the smoothed IR temperature (first-order
filter, time constant 120 s) has been within 0.5 °C of the target for
300 s. These are constants of the script. It is false on a run without a
usable reading, outside the tolerance, and whenever the script is
inactive.

| Deviation from legacy | Reason |
|---|---|
| The on/off switch (`Thermostat.ON`) is the activation; a deactivated script's heater goes to 0 | script system; replaces the legacy thread hand-over |
| The MPC pumping factor is `hw.pump1.rate` instead of `Pump1.target × Pump1.ON × OD.ON` | the same value: the rate is 0 when the regulation is off |
| Without a usable IR reading (no answer, a reading that fails or does not arrive within the period, or a glitch the HAL replaced by the previous value) the duty is the integral alone, lowered by 0.02 per run (0 within 50 runs, 25 min); no P, no MPC. Logged at the first such run and when the duty reaches 0 | legacy regulated on the stale value and exited the whole program after 10 bus errors; here faults are handled by the HAL and the controller degrades in the safe direction |
| `thermalized` and its filter | new; `od_calibration` waits for it |
| The period is a constant; the duty is the only output | the HAL derives the heater's on/off from the duty |

The legacy gains are kept. They are slow by design: from a cold start to
35 °C the temperature is within 0.5 °C after 6 to 7 minutes on the device
and `thermalized` after about 15 to 19 minutes
([measurements/thermostat-convergence-2026-12-10.md](measurements/thermostat-convergence-2026-12-10.md)).

### 10.3 `od_calibration`

Measures the OD zero of the experiment with a medium of known OD in the
vial, and exports it for the cycle. It replaces the legacy `CalibrateOD`
action (app.py:1543), which took a single reading on request.

| Variable | Kind | Default | Meaning |
|---|---|---|---|
| `true_od` | option | 0 | OD of the medium in the vial (0 for a blank) |
| `rel_tol` | option, advanced | 0.003 | relative tolerance of the settling test |
| `n_min` | option, advanced | 10 | window: the number of readings that must agree (3 to 200) |
| `interval_s` | option, advanced | 30 s | time between two measurements (6 to 3600) |
| `stir_level` | option, advanced | 0.5 | stirrer level while waiting and between readings |
| `zero` | export | 0 | the raw laser reading that corresponds to OD 0 (legacy `OD0`), 0 to 100 000 |
| `calibrated` | export | false | a zero has been accepted in this experiment |
| `calibrated_at` | export | −1 | experiment time of the last accepted calibration |
| `status` | export, `persist: false` | `idle` | `idle`, `waiting_temperature` or `measuring` |
| `readings`, `mean`, `std_error`, `slope`, `message` | exports, `persist: false` | | progress: readings taken, the window's mean and standard error, the drift in counts/min, what the script is waiting for |

Sequence, on a 5 s tick:

1. Wait until `thermostat.thermalized` is true. The script reads no
   temperatures itself; if the thermostat is not active, the wait does not
   end and the user cancels by deactivating.
2. Every `interval_s`: stirrer off, 5 s later 4 laser readings,
   stirrer on again. If the temperature leaves the
   tolerance, start over at 1.
3. The readings have **settled** when the window of the last `n_min`
   readings is full, the standard error of its mean is at most
   `rel_tol × mean`, and the drift over the window (least-squares slope ×
   time span) is at most `rel_tol × mean`. Otherwise `message` says what
   is missing.
4. The zero is the raw value that reads as `true_od` by the inverse of the
   OD formula, computed from the window's mean. A zero outside
   0 … 100 000 is not accepted: the script keeps measuring, says so in
   `message` and warns once.
5. On success: export `zero`, `calibrated`, `calibrated_at`, write
   `record(#{ zero, raw, true_od })`, emit `od_calibration.settled` and
   `deactivate()`.

There is no timeout. Cancelling is deactivating; the previous zero stays.
The result lives for the experiment (the three result exports are
persisted); a new experiment starts uncalibrated.

| Deviation from legacy | Reason |
|---|---|
| A script that waits for the temperature and for settled readings instead of one reading on a button press | decided by the user: the zero is taken at the culture temperature, from settled readings, without the user judging when |
| A zero outside 0 … 100 000 is refused (legacy clamped it) | decided by the user: the script keeps measuring and reports the problem instead of storing a limit value |
| The cycle cannot start uncalibrated (legacy used 65 000) | decided by the user: every experiment has its own calibration |
| Only the laser path | the legacy LED F / LED A OD paths were unreachable without editing the code |

### 10.4 `cycle`

The experiment cycle: OD measurement, turbidostat or chemostat
regulation, pumps, stirring, fluorescence. One script ports legacy
`runExperiment` (app.py:2152), `RegulateOD` (app.py:1949), `Zigzag`
(app.py:2064), `MeasureOD` (app.py:1638) and `MeasureFP` (app.py:1705).
Activation is refused with "OD not calibrated in this experiment: run the
calibration first" unless `od_calibration.calibrated`.

Options and writable exports:

| Variable | Default | Range | Meaning (legacy) |
|---|---|---|---|
| `mode` | `turbidostat` | `turbidostat`, `chemostat`, `off` | the regulation (`OD.ON`, `Chemostat.ON`); `off`: measure only, pumps 0 |
| `od_target` (export, writable) | 0.5 | 0 … 10 | OD set-point (`OD.target`) |
| `chemostat_p1` | 0 | 0 … 1 | pump 1 rate in chemostat mode (`Chemostat.p1`) |
| `zigzag` | false | | zigzag dithering and growth-rate estimation (`Zigzag.ON`) |
| `zigzag_width` | 0.04 | 0 … 1 | half width of the zigzag band (`Zigzag.Zig`) |
| `volume_ml` | 20 | 1 … 50 | culture volume (`Volume.target`) |
| `stir_on`, `stir_level` | true, 0.5 | 0 … 1 | stirring between measurements (`Stir`) |
| `min_mix_s` | 20 s | 0 … 600 | minimum stirring between a pump-out and the next cycle's start |
| `pump1_direction`, `pump2_direction` | 1 | −1 … 1 | +1 forward, −1 reverse |
| `fpN_enabled` (N = 1, 2, 3) | false | | fluorescence measurement N (`FP1.ON` …) |
| `fpN_led` | LEDB, LEDD, LEDE | `LEDA` … `LEDG`, `LASER650` | excitation |
| `fpN_base_band` | CLEAR | a band | base band |
| `fpN_emit1_band`, `fpN_emit2_band` | nm510/nm550, nm583/nm620, nm620/nm670 | a band; emit2 also `OFF` | emission bands |
| `fpN_gain` | 10 | 0 … 10 | AS7341 gain index (10 = 512×) |

Exports written by the script: `od` (the last OD), `growth_rate` (1/h, the
zigzag estimate), `fpN_base`, `fpN_emit1`, `fpN_emit2`, and `cycles` (the
number of the current cycle, set after its measurement). One `record()`
row per cycle: `od`, `od_target`, `growth_rate`, `pump1`, `pump2` (the
signed rates of this cycle) and the nine `fp` values.

Events: `cycle.started` (the stirrer goes off), `cycle.measured` (the
measurement and regulation are done; `cycle.od`, `cycle.fp*`,
`cycle.growth_rate` and `cycle.cycles` are this cycle's) and
`cycle.pumped_out` (0.5 s after pump 2 stopped). None is emitted after a
failed measurement.

**The sequence** is the one of section 9.4. A cycle starts when a 5 s tick
finds that 60 s have passed since the previous start, that the previous
cycle has ended, and that the culture has been stirred for `min_mix_s`
since the last pump-out. A delayed start is logged once with its reason.
Normally (turbidostat: the pump-out takes at most 16 s) cycles start every
60 s as in legacy.

**Measurement.** OD is the mean of the ODs of 4 laser readings (each
converted with the legacy formula, then averaged, as legacy does);
temperatures; FP 1 to 3 if enabled.

**Regulation, mode `turbidostat`** (`regulate_od`, legacy `RegulateOD`):
pump 1's rate is the dilution that would bring the OD to the target within
one cycle, computed from `ln(target / od)`, the time since the previous
cycle and the volume; two integrators; a reduced gain near the set-point;
0 after a jump in OD above 0.04; clamped to [0, 0.02]. Kept quirks: no
pumping in the first two cycles; pump 2 = 4 × pump 1 + 0.07; every fifth
cycle pump 2 = 0.25 to flush the outlet; after cycle 15 both pumps stay
off when nothing was pumped in recently (`pastpumping`, with its window of
nine older records that leaves out the newest).

**Mode `chemostat`:** pump 1 runs at `chemostat_p1`; the pump 2 rules are
the same.

**Zigzag** (`zigzag_step`, legacy `Zigzag`): with `zigzag` on, the
set-point used by the regulation alternates between "grow" (an
unreachable target of 5.0) and "dilute to `od_target` − 1.5 × width", so
the OD moves up and down through the band `od_target ± zigzag_width`.
While the culture grows undisturbed the growth rate is estimated from
consecutive ODs with a learning rate of 0.05 and exported as
`cycle.growth_rate`.

**Outputs.** Pump 1 runs on its slow PWM (`hw.pump1.rate`), continuously, as
in legacy. Pump 2 pumps out once per cycle for `hw.pump2.period × rate`
seconds as a HAL-timed run; the stirrer stays off until 0.5 s after it has
stopped.

| Deviation from legacy | Reason |
|---|---|
| A failed measurement restores the stirrer, stops pump 1, logs an error and skips the regulation of that cycle | legacy went on with a raw reading of 1 (OD ≈ 14, pump at its clamp) or exited |
| The time between measurements is taken start to start. If it is unknown (first cycle, restart with an unconfirmed clock) or longer than three periods, pump 1 is 0 for that cycle and the growth-rate estimate is not updated; the integrators are untouched | a resume after downtime must not dose for the downtime |
| The growth estimate is scaled with the real time between cycles instead of a fixed 60 per hour | identical at 60 s; correct when a cycle is late |
| Pump 2 is one HAL-timed run; the next cycle starts only after the previous has ended and after `min_mix_s` of stirring | scripts cannot sleep; legacy slept through the pump-out and, with a long pump-out, started the next cycle without any stirring |
| `volume_ml` has a minimum of 1; `pastpumping` with fewer than 10 records sums what exists; a zero time difference gives no growth term | legacy crashed (division by zero, index error) |
| Pump 2's rate is clamped to [−1, 1] | `chemostat_p1` near 1 would ask for more than continuous pumping |
| The cycle runs only as a script inside an experiment; switching it on is the activation, and there is no `enabled` option | script system |
| Measurements switch other lights off for the reading | measurements are atomic in the HAL |
| Pumps 3 and 4, the `biofilm` spectra and the terminal output are not ported; `record()` replaces the legacy record lists and CSV row | not needed for the standard experiment |

### 10.5 `light`

Light actuation (legacy `LightActuation` / `SetLightActuation`,
app.py:1321-1347): one chosen LED, or the laser, is on from the end of a
measurement until the next cycle starts, and off during settling and
measuring.

| Variable | Kind | Default | Meaning |
|---|---|---|---|
| `enabled` | option | true | legacy `Light.ON` |
| `led` | option | `LEDD` | `LEDA` … `LEDG` or `LASER650` |
| `level` | option | 0.1 | intensity, 0 to 1 |
| `active` | export, recorded | false | the light is on now |

On at `cycle.measured`, off at `cycle.started`. A 2 s tick applies changes
of the options while the light is on, and switches the light off 60 s
after the last `cycle.measured` if no new cycle has started (the cycle was
switched off, or its runs fail).

| Deviation from legacy | Reason |
|---|---|
| The LED and its level are options of this script (legacy used the LED's own target from the LED panel) | ownership: the script owns the LEDs it may switch |
| LED H, LED I and the virtual white LED are not offered | the virtual LED ties B and I together |
| No separate light record; `light.active` is recorded | records come from variables |

`light` and `c1` both own LED D and LED F and cannot be active together.

### 10.6 Custom programs C1 to C6

Ports of the branches of legacy `CustomProgram` (app.py:1138). Each needs
`cycle` and runs once per cycle. The legacy parameter file
(`InputParameters_M?.csv`) and `Custom.Status` are replaced by options,
which can be changed at any time.

| Script | Purpose | Options (default) | Exports |
|---|---|---|---|
| `c1` | optogenetic integral control of the FP 1 emission ratio (`cycle.fp1_emit1`) with a green (LED D) and a red (LED F) LED, each on for a share of 30 s per cycle (legacy `CustomLEDCycle`, app.py:1304) | `setpoint` (0), `balance` (0.5), `ki` (0), `kp` (0), `green_level` (0.1), `red_level` (0.1) | `green`, `red` (shares), `integral`; all recorded |
| `c2` | UV integral control of the growth rate: UV = −(kp × error + integral), the integral kept ≤ 0 | `setpoint` (0 1/h), `kp` (0.005), `ki` (0.00002) | `uv_level`, `integral`; recorded |
| `c3` | as `c2` with a second integrator that works only within ±0.3 of the target, and an exponential output map | `setpoint`, `kp`, `ki` as `c2`, `ki2` (0) | `uv_level`, `integral`, `integral2`; recorded |
| `c4` | UV rising exponentially with the number of cycles: 0.001 × exp(t × rategain) | `rategain` (0.01), `start` (0) | `uv_level`, `timept`; recorded |
| `c5` | a UV dose every 300 cycles, doubling each time: `dose0 × 2^k` seconds at full power; a dose below 30 s is given as 30 s at lower power | `dose0` (30 s), `start` (0), `max_dose_s` (3600 s) | `uv_level`, `timept` (recorded), `dose_s` |
| `c6` | as `c5`, but the dose stops doubling after the third doubling | as `c5` | as `c5` |

`c1` to `c4` run at `cycle.measured` (legacy started the program right
after the regulation). `c1` needs FP 1 enabled in the cycle; `c2` and `c3`
need `cycle.zigzag` on, since they control `cycle.growth_rate`. `c5` and
`c6` run at `cycle.pumped_out` (legacy slept for pump 2's on-time first)
and give their dose as one HAL-timed `pulse` with a `dose_done` event.
`c2` to `c6` all own the UV LED: one of them at a time.

| Deviation from legacy | Reason |
|---|---|
| LED shares and UV doses are HAL-timed pulses instead of sleeping threads | scripts cannot sleep; the output goes off even if the script fails |
| Deactivating a program switches its LEDs / the UV off (legacy left them on) | ownership is released |
| `c5` / `c6`: a dose is capped at `max_dose_s` (default 3600 s) | the HAL limits a pulse to 3600 s; the legacy dose doubled without bound |
| `c3`: the controller output is limited to 1 before the exponential; `c4`: the exponent is limited to 50 | legacy raised `OverflowError`; the level is clamped to [0, 1] anyway |
| `c3` `ki2` and `c4` `rategain` have defaults (0 and 0.01) | the legacy parameter file gave none |

### 10.7 `legacy_control`

The legacy software in one script, replicating `app.py` as exactly as the
runtime allows: the experiment cycle, thermostat, turbidostat, chemostat,
zigzag, light and OD calibration. It is an alternative to `thermostat`,
`cycle`, `od_calibration` and `light`, and needs none of them; it cannot
be active at the same time as they are, since it owns the heater, the
stirrer, pumps 1 and 2, the LEDs and the laser. `light` and the custom
programs do not work with it (they need `cycle`).

Activation is legacy's "Experiment start" (which also starts the
thermostat), deactivation "Experiment stop". The switches of the legacy UI
are options: `thermostat_on` (default on), `od_on`, `chemostat_on` (has an
effect only with `od_on`), `zigzag_on`, `light_on`, `fpN_on` (default
off). To calibrate, put a medium of known OD into the vial, wait for a
cycle, and write its OD to `calibrate_od`; until then `od_zero` is
legacy's 65 000. The switches, `stir_level` and `light_level` act at once
(`on(updated(..))`), as in legacy; the set-points act where legacy reads
them, at the next regulation step.

It keeps what `cycle` and `thermostat` deliberately changed: for example
the cycle time (no `min_mix_s`), the growth term's one-cycle-old time
difference, the unclamped pump 2 target, pump 1's restart in every cycle,
and regulating on a failed OD measurement (as a raw reading of 1). The
script's header lists the event chain (what triggers what), the quirks and
the deviations that remain.

---

## 11. Testing a script

**Load check.** A script that is in the library directory is loaded for
the library listing, and a configuration is validated before a join
(section 2.2). Syntax errors, top-level rule violations and missing
`needs` show up there, with line and column, before anything runs.

**`chibioctl script test`** runs a script on a simulated reactor in
accelerated (virtual) time, in one process, without hardware and without
the rest of the stack:

```sh
chibioctl script test my_probe.rhai --sim 30m
chibioctl script test my_ctrl.rhai --sim 6h --lib std/thermostat.rhai \
    --init thermostat.target=30 --temp 22 --records 100
```

| Option | Meaning |
|---|---|
| `--sim <duration>` | simulated time (`90s`, `30m`, `6h`); hours run in seconds |
| `--name <name>` | the script's name; default: from the file name (`my-probe.rhai` → `my_probe`). It must be the name the script uses for its own variables |
| `--lib <path>` | attach a library script as well (repeatable), e.g. `std/thermostat.rhai` |
| `--with-std` | attach `std/thermostat.rhai` and `std/cycle.rhai` as well |
| `--script-dir <dir>` | the library (default `$CHIBIO_SCRIPT_DIR`, else `./scripts`) |
| `--init VAR=VALUE` | set an option or writable export before the scripts are activated (repeatable) |
| `--temp <°C>` | initial temperature of the simulated culture (default 25) |
| `--seed <n>` | seed of the simulator's noise |
| `--records <n>` | print only the last `n` records (default 40; 0 = all) |

It runs the complete reactor runtime (variable store, adapters, script
host, coordinator, storage in a temporary directory) on the simulator
backend of the HAL with its default safety limits and a trusted clock. It joins the scripts, applies `--init`,
activates **every** attached script in the order library scripts, then
the script under test, runs for the given time and prints the records, the
state of each script with its last error, the script's exported variables
and the alerts. With the global `--json` flag the result is one JSON
document. The exit code is 1 if any run failed (`script_error`), if a script's last
run was still failed at the end, or if the simulation stalled.

Because every script is activated at the start, a set that contains
`cycle` cannot be started this way: `cycle` needs `od_calibration` in the
set and refuses its activation until a calibration has finished. Scripts
that build on the cycle are tested with the two methods below.

**The full stack on the simulator.** `chibio-supervisor` can run the whole
system against the simulator on any computer
([DEVELOPMENT.md](DEVELOPMENT.md), "Running the full stack"). Scripts are
then driven exactly as on the device: create an experiment, join with
`--script NAME=file.rhai` or library scripts, set options, run the
calibration, activate, and watch with `chibioctl reactor <dev> status`,
`records --follow`, `vars` and `script-state <script>` (the committed
`persist` and `state`) or in the web UI. `chibioctl sim inoculate` sets
the simulated culture's density.

**Rust tests.** The standard scripts are tested in
`crates/chibio-control/src/runtime/tests/std_scripts.rs`
([DEVELOPMENT.md](DEVELOPMENT.md), "Building and testing on the host"):

* *characterisation*: script functions are called through the runtime's
  engine and compared with vectors recorded from the legacy code
  (`tests/fixtures/vectors/`: `thermostat.json`, `regulate_od.json`,
  `regulate_od_random.json`, `zigzag.json`);
* *simulation*: scripts, store, adapters and the HAL core on the simulator
  backend and a virtual clock, e.g. a standard experiment that must hold
  OD and temperature for hours, chemostat mode, zigzag, the calibration,
  the thermostat's blind mode with a failing IR thermometer, and timing
  cases such as a pause just before a cycle start.

A new control script that ports legacy logic should get the same two
kinds of test: vectors from `app.py` for its control law, and a simulated
run for its sequence.

**On the device.** Only after the script behaves on the simulator, and
only within the rules for the lab hardware: targets of at most 35 °C, stirring at 0.5, pumps for a few seconds with
the tubing unconnected ([DEVELOPMENT.md](DEVELOPMENT.md), "Running tests
on the device"). `chibioctl` enforces these limits for the commands that
drive outputs.
