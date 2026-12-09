# Events for scripts and the HAL, and an event-driven control loop

Status: **partly implemented.** Script events (`emit`, `emit_after`,
`on(event(..))`, §3.1 and §4) are implemented and documented in
SCRIPTING.md §3.6; `cancel_event` was dropped (decision E-8). HAL-timed
actuations with completion events (`pump_run`, `pulse`, §3.2, §5) are
implemented, simplified (see the note in §3.2) and documented in
SCRIPTING.md §5.1. Deferred: runtime events (§6), variable-change events
(§7). Contract changes (§10)
need the user's sign-off. It builds on
[SCRIPT-SLEEPS.md](SCRIPT-SLEEPS.md), whose §6 (variable-change events only)
it replaces. Precise actuation timing in the HAL is a prerequisite and is
being fixed separately (branch `rust-wp-hal-precise-timing`).

---

## 1. Why

Today a script can react only to time (`every`, `after`). Physical
processes such as a pump run, a stirrer spin-up or an LED pulse are timed by
the HAL, but scripts cannot see when they end. So they either sleep through
them (the `cycle` script's pump-out sleep, which fails the script on a legal
setting, TIMING-REVIEW T22) or guess the end time. Scripts that depend on
each other poll exported variables every 2–5 s (`light` and the custom
programs poll `cycle.light_until` / `cycle.cycles`), which adds lag and
couples them to the cycle's internals.

Principles:
1. **Start, then react.** A script starts a timed physical process and
   handles its completion as an event. Waits between physical actions
   (settling before a measurement) are delayed events (`emit_after`), so no
   standard handler sleeps. **`sleep` is removed** (implemented, see
   SCRIPTING.md §3.3): scripts are written in continuation style.
2. **The HAL reports what happened.** A completion carries the actual start
   and stop times and why it ended. The records then hold the real dose.
3. **Scripts talk through events.** A script broadcasts what happened
   (`cycle.measured`), and others react. Exported variables remain for
   state ("current OD"), and events are for occurrences ("a measurement just
   finished").
4. **Same guarantees as timers.** Handlers of one script never overlap.
   Delivery is in time order. Effects (state, emitted events, one-shots) are
   committed only by a successful run. Everything survives a restart
   consistently.

---

## 2. Event model

An event has:

| Field | Meaning |
|---|---|
| `name` | `<source>.<name>`, e.g. `cycle.measured`, `cycle.pumpout_done`, `runtime.resumed` |
| `source` | a script name, or `runtime` |
| `time` | experiment time `t_exp` at which it occurred (for a HAL completion: when the pump actually stopped) |
| `seq` | per-reactor sequence number, strictly increasing: the delivery order |

**Events carry no data.** An event is a signal that something happened.
Information travels the usual ways: a script keeps its own in `state`,
publishes what others need as exported variables, and the runtime exposes
the details of completed actuations as read-only variables of the resource
(§3.2). A subscriber reads them when its handler runs. This keeps events
small, schema-free and cheap to persist. The price is that a subscriber
sees current values, not a snapshot taken when the event occurred (§3.3).
Optional data can be added later without breaking scripts.

Kinds:
- **Script events**, from `emit(..)` (§3.1).
- **Completion events** of actuations started with a `done` tag (§3.2).
  They are emitted on behalf of the script that started the actuation, so
  they are named after it.
- **Runtime events**: `runtime.started`, `runtime.resumed`, `runtime.paused`,
  `runtime.unpaused`, and `<script>.failed` on behalf of a script that
  failed (§6).
- Later: **variable-change events** (§7).

Scope: one reactor. Every script of the reactor's run can subscribe to every
event of that reactor. Events between reactors are out of scope for v1 (a
later supervisor-level relay can add them).

---

## 3. Script API

### 3.1 Emitting and subscribing

```rhai
// top level
on(event("cycle.measured"), "handle_measured");   // any script's event, by full name
on(event("runtime.resumed"), "handle_resumed");

// in a handler
emit("measured");                    // → event "cycle.measured" if this script is `cycle`
emit_after(5.0, "settled");          // → "cycle.settled", 5 s from now
```

- `emit(name)`: `name` matches `[a-z][a-z0-9_]{0,31}` and is prefixed with
  the script's name. The names `failed` and `stopped` are reserved for the
  runtime (§6). Handlers only. The event is
  **published when the run completes successfully**, like `state` and
  one-shots. A failed run publishes nothing.
- `emit_after(d, name)`: the same event,
  occurring `d` seconds after the call (`0 ≤ d ≤ 86 400`). Its `time` is
  `now()` at the call + `d`, so the delay counts from the moment the
  script acted (e.g. switched the stirrer off), not from the end of the
  run. Like `emit`, it is **scheduled only if the run succeeds**; a failed
  run's delayed events are discarded. Until it occurs, the event is
  pending: it is persisted like a one-shot timer and is delivered after a
  restart, at once if its time has passed (then `ev.now − ev.time` shows
  the lateness).
  - There is no cancel (E-8): a receiver that may get a stale delayed
    event checks `state` (e.g. a phase or cycle number).
  - It is broadcast like any event: every subscriber of `<script>.<name>`
    gets it at its time, in order with the other events and timers.
  - Difference from `on(after(d), "h")`: `after` calls one handler of the
    same script and is invisible to other scripts.
    `emit_after` is the general form. `after` stays for compatibility and
    simple self-timers.
  - Timing precision is the runtime's timer (ms). For a physical
    on/off whose length matters (a dose, a light pulse), use the HAL-timed
    actuations of §3.2 instead.
- `on(event(full_name), "handler")`: top level only, checked at load. A
  script also receives its own events if it subscribes to them, which is
  useful for state machines.
- The `ev` argument of an event handler has `ev.handler`, `ev.event` (the
  full name), `ev.source`, `ev.time` (when it occurred), `ev.now`
  (when this run started), and `ev.seq`. The timer fields (`dt`, `missed`,
  ...) do not apply.

### 3.2 Actuations with a completion event

> **As implemented** (SCRIPTING.md §5.1): the status variables live in the
> runtime's namespace `actions` (`actions.pump2_running`, `_last_ran`,
> `_last_reason`), because a resource namespace is owned as a whole; there
> are no `last_started` / `last_stopped` / `last_requested` / `last_dir` /
> `last_level` variables (the `done` event's `ev.time` is the stop time) and
> no completion records yet. A call the HAL rejects ends at once with
> reason `error` (and its `done` event). `stir_set` is not implemented.
> The rate / level of the resource must be 0 (checked at the call).

```rhai
pump_run("pump2", 5.7, #{ dir: 1, done: "pumpout_done" });
pulse("led_d", 0.1, 12.0, #{ done: "green_done" });   // LED / UV: level for seconds, HAL-timed
stir.level = 0.5;                                      // as now; optional: stir_set(0.5, #{ done: "stir_ready" })
```

- `pump_run(ns, seconds, opts)`: non-blocking. The script must own `ns`.
  `0 < seconds ≤ max_pump_run` (300 s). `opts.dir`: +1 (default) or −1. It
  replaces a run already going on that pump (the replaced run completes with
  reason `replaced`).
- `pulse(ns, level, seconds, opts)`: an output at `level` for `seconds`,
  switched off by the HAL at the deadline. This is for `led_*`, `uv` and
  `laser`; it replaces the custom programs' `after(d, "off")` timers. Not
  for `heater`, which stays duty + TTL.
- `opts.done`: the event name to emit on completion (prefixed with the
  script's name). Without `done`, the completion only updates the
  variables below and is recorded.
- **The actuation is issued when the run completes**, like `emit`, so a
  failed run starts no pump. Inside a run the order of actuations is kept.
  (**Decision E-1**, extended: *all* effects of a run, including writes to
  device variables, apply when it returns; implemented for writes,
  `state`, `after` and `record`, see SCRIPTING.md §3.4.) Design rule:
  measurements first, effects last; a step that must happen before a
  measurement ends the handler.
- **Completion details** are read-only variables of the resource, updated
  when the HAL reports the completion and *before* the event is queued:

| Variable | Meaning |
|---|---|
| `pump2.running` | bool: a timed run is in progress |
| `pump2.last_requested` | requested seconds of the last completed run |
| `pump2.last_started`, `pump2.last_stopped` | `t_exp` when the HAL switched it on and off |
| `pump2.last_actual` | `last_stopped − last_started` (s) |
| `pump2.last_dir` | +1 / −1 |
| `pump2.last_reason` | `completed` · `replaced` · `stopped` (`duration 0`, `stop_pumps`) · `lease_lost` · `fault` (device faulted/absent, emergency off) · `hal_restart` |

  The same set exists for every resource that `pulse` can drive (`led_a` …,
  `uv`, `laser`; `last_level` instead of `last_dir`). Only one timed action
  per resource runs at a time, so "the last completed one" is well defined.

- Every completion is also written as a record (`<resource>.last_*`
  values), whether or not anyone subscribes. The experiment
  data then contains every dose as it really happened.
- `pumpN.rate` / `period` (slow PWM) stays for manual and continuous use
  and has no completion events. A script uses one style or the other per
  pump (checked at run time).

### 3.3 Reading values in an event handler

A handler reads current values: exports of the emitting script
(`cycle.od`), its own `state`, the resource's `last_*` variables. Because
the emitting script's handlers run one at a time, an export cannot change
between the emitter's `emit` and the end of that run. It can change before
a slow subscriber runs, if the emitter has run again in between: for
example, a subscriber that lags a whole cycle sees the next cycle's OD. A
subscriber that cares checks a counter the emitter exports (`cycle.cycles`)
or, for completions, `ev.time == pump2.last_stopped`. With handlers taking
milliseconds to seconds and a 60 s cycle, this is a corner case.

---

## 4. Delivery semantics

- **One queue per script** for timers and events. Items run in order of
  occurrence (`time`, then `seq`; timers by due time, as now). A handler is
  never interrupted, and an event arriving during a run waits. A delayed
  event gets its `seq` when it occurs, not when it is scheduled, so `seq`
  order and `time` order agree.
- **Exactly once within a process.** Each queued event triggers exactly one
  run of each subscribed handler. A failed run consumes its event, as with a
  timer tick (no retry). The periodic timers are the backstop for anything
  that must not stop.
- **No coalescing** for script and completion events: they are discrete
  facts. Variable-change events (§7) coalesce.
- **Limits:** ≤ 100 `emit`/actuation calls per run (else a run error);
  ≤ 1000 queued events per script (on overflow the oldest is dropped with a
  `script_log` warning). Loops between scripts (A emits
  on B's event and B on A's) are possible but always asynchronous, and the
  limits make a storm visible rather than fatal to other scripts.
- **Paused run** (device faulted or absent): events are queued.
  Completions arrive with reason `fault`.
- **Stop:** queued and delayed events are kept with the timers (as
  implemented: a stop / start within the experiment continues from the
  committed timers, SCRIPTING.md §8), and are delivered after the start.
- **Persistence:** pending queues, pending delayed events (`emit_after`,
  with their ids) and the last HAL event `seq` acknowledged are part of the
  checkpoint (STATE.md §5), together with `state` and timers.
  After a crash the reactor restores a consistent cut: events emitted by
  runs after the checkpoint are lost together with those runs' `state`
  changes. HAL completions after the checkpoint are fetched again from the
  HAL (§5) and delivered then.

---

## 5. HAL side

### 5.1 Precise timing (prerequisite, in progress)

Today pump stops and spin-up steps happen on the 250 ms safety tick and wait
behind the slot's running executor job (up to ≈ 2–4 s during a spectrum).
The fix (branch `rust-wp-hal-precise-timing`) gives timed actions their own
deadline wake-ups and lets them run between the backend calls of long jobs.
The 250 ms tick stays as the safety backstop. Completion events report the
actual times, so any remaining error is at least visible.

### 5.2 Completions

**Implemented** (branch `rust-wp-hal-completions`: `chibio-api::hal`,
`chibio-hal-core`, `chibio-rpc`; RPC.md §3a, SAFETY.md §2). Deviations from
the sketch below, all decided with the user's contract sign-off:

- The record is `ActionCompletion { seq, tag, action, requested, ran, age,
  reason }` (no `device`, which the per-device buffer implies, and no
  absolute `started_mono` / `stopped_mono`): `ran` is the on-time (start write
  done to stop write done) and `age` the time since the stop **at the moment
  the reply is built**. The reactor converts: `stopped = reply_received - age`
  (monotonic clock, minus at most the RPC latency), `started = stopped - ran`.
  `action` is `Pump { pump, direction }` or `Pulse { output, level }`.
- `reason` is `completed | replaced | stopped | lease_lost | fault`.
  (`hal_restart` is made up by the reactor side when `instance_id`
  changes; the HAL never sends it.) A pulse replaced by a later `set_outputs`
  / `pulse` completes `replaced`; level 0 via `set_outputs`, `run_pump(..,
  0, ..)` and `stop_pumps` complete `stopped`; device fault / absent / watchdog
  pause / re-init and `all_off*` complete `fault`.
- A `tag` on a zero-duration `run_pump` (a stop) is ignored; only
  starting actions are tagged. The HAL records lease-loss completions like
  all others; not delivering them to a failed script is the reactor's choice.
- `wait_events` works for any known device (also `Absent` / `Faulted`, where
  the buffer stays readable) and needs no lease; it returns `Absent` only for
  a device the HAL has never seen. A buffer of 1024 per device, `truncated`
  reports a gap.
- Completion is recorded when the stop write has returned. Under a failing
  bus that can be later than the deadline (the safety pass retries); `ran`
  then shows it.

- `run_pump` (and a new `pulse`, i.e. `set_outputs` with a deadline-off,
  which TTL nearly is already) takes an optional `tag: u64`, chosen by the
  reactor. The HAL records each tagged action's completion: `{seq, device,
  tag, resource, dir, requested, started_mono, stopped_mono, reason}`.
- The HAL keeps a ring buffer per device (e.g. 1024 entries) with a
  per-HAL-instance `instance_id` (random at start) and `seq`.
- **New RPC** `Reactor::wait_events(after_seq, max_wait) -> {instance_id,
  events}`: a long poll that returns as soon as there is an event after
  `after_seq`, or after `max_wait` (e.g. 5 s) with none. The reactor process
  runs one thread for it. This avoids server push in the RPC layer (RPC.md
  §8: "None in v1").
- **HAL restart** (`instance_id` changed): the HAL switched everything off at
  start, so the reactor completes every action it had in flight with reason
  `hal_restart`, at the time it noticed. The adapters already re-apply
  outputs after a `boot_epoch` change. Completed timed actions are **not**
  re-issued: a dose is never repeated automatically.
- **Times:** HAL and reactor run on the same machine and use the same
  monotonic clock, so `started_mono` / `stopped_mono` convert exactly to
  `t_exp`.
- **Lease loss:** if the owning script fails, its lease is released and the
  HAL stops its pumps and pulses. The completions (reason `lease_lost`) are
  recorded but not delivered, because the script is `Failed`.

---

## 6. Runtime events

> **Deferred** (the user, 2026-12): not needed for now.

| Event | When | Details readable as |
|---|---|---|
| `runtime.started` | first event after a start | — |
| `runtime.resumed` | after a process or HAL restart, or a resume | `runtime.gap` (s), `runtime.dt_reliable` |
| `runtime.paused` / `runtime.unpaused` | device faulted/absent and back | `runtime.pause_reason` |
| `<script>.failed` | that script became `Failed` (emitted by the runtime on its behalf) | the `script_failed` record and alert |
| `<script>.stopped` | reserved: that script was detached from a running run (later) | — |

Example: `light` subscribes to `cycle.failed` and switches its LED off,
instead of waiting for `light_until` to pass.

---

## 7. Later: variable-change events

`on(changed("temp.ir"), "h")` and `on(crossed("temp.ir", 36.0), "h")`.
Delivery is coalesced: one event, the handler reads the variable's current
value, and `ev.changes` says how many changes were merged.
This is useful for alarms and for UI-written variables (`od_target`). It is
not needed for the control loop once completions exist, so it comes after
§3–§6.

---

## 8. The control loop, event-driven

### 8.1 Cycle definition (from SCRIPT-SLEEPS.md §5)

The cycle is the measurement and control interval `T` (option, default
60 s), in phases:

```
| settle 5 s     | measure m | dose: pumps, stirrer off | mix: stirrer on (≥ M) |
^ tick           ^ cycle.settled (emit_after 5 s)
  cycle.started              ^ cycle.measured           ^ cycle.dosed  (0.5 s after pump 2's completion)
```

Doses are validated so that `5 + m + t2 + 0.5 + M ≤ T` for every accepted
setting (SCRIPT-SLEEPS.md §5.2, P2). If dosing is still running at the next
tick anyway (the HAL was late, a re-run), the measurement starts when it
ends (P4). That is the only case in which a cycle stretches. It is logged.

### 8.2 `cycle.rhai` (sketch)

```rhai
on(every(PERIOD), "handle_tick");
on(event("cycle.settled"), "handle_settled");
on(event("cycle.pumpout_done"), "handle_pumpout_done");
state.phase = "idle";                       // idle | settling | measuring | dosing
state.tick_pending = false;
state.n = 0;

fn handle_tick(ev) {
    if state.phase != "idle" { state.tick_pending = true; log_warn("cycle overrun"); return; }
    start_cycle();
}

// Part 1: stop stirring and schedule the end of the settle. Takes milliseconds.
fn start_cycle() {
    state.tick_pending = false;
    state.n += 1;
    state.phase = "settling";
    stir.level = 0.0;
    cycle.cycles = state.n;                 // export: the cycle now running
    emit("started");
    emit_after(SETTLE_S, "settled");  // physical: let the liquid settle
}

// Part 2: the liquid has settled; measure, regulate, start the doses.
fn handle_settled(ev) {
    if state.phase != "settling" { return; }
    state.phase = "measuring";
    let od = measure_od(4);
    // temperatures, FP, regulation (regulate_od unchanged; dt from now() - state.last_t) ...
    cycle.od = od;                          // exports first (fp…, growth_rate likewise),
    emit("measured");                       // then the signal; subscribers read cycle.od
    let t1 = 1.05 * PERIOD * p1.abs();      // legacy amounts
    let t2 = 1.05 * PERIOD * p2.abs();
    if t1 > 0.0 { pump_run("pump1", t1, #{ dir: sign(p1), done: "pump1_done" }); }
    if t2 > 0.0 {
        pump_run("pump2", t2, #{ dir: sign(p2), done: "pumpout_done" });
        state.phase = "dosing";
    } else {
        end_dosing();
    }
}

fn handle_pumpout_done(ev) {
    if state.phase != "dosing" { return; }
    on(after(0.5), "handle_pumpout_settled");        // legacy +0.5 s before stirring again
}

fn handle_pumpout_settled(ev) { end_dosing(); }

// sign(x): +1 / -1 helper (not shown)
fn end_dosing() {
    state.phase = "idle";
    emit("dosed");
    if state.tick_pending { start_cycle(); } else { restore_stir(); }
}
```

Notes:
- No standard handler sleeps. The longest handler is the measurement
  (`settled`: OD, temperatures, up to three FPs ≈ 4.4–7.2 s nominal, §3 of
  SCRIPT-SLEEPS.md) for every setting. Everything else takes milliseconds.
  The `every` deadline is then a "wedged" detector, as intended.
- The settle is measured from the stirrer-off write. The HAL applies that
  write within milliseconds (the adapter applies desired values at once), so
  `emit_after(5)` gives the same 5 s as legacy's `sleep(5.0)`
  (`app.py:2172`).
- While the cycle settles, other scripts can run: the thermostat, the
  light, the custom programs. In today's design the cycle's thread is
  blocked for those 5 s; that was harmless, since scripts have their own
  threads, but it is no longer needed.
- No stale-event check is needed: only one `settled` can be pending, and
  the phase gates it. A script that aborts a cycle (e.g. on
  `runtime.paused`) sets the phase back, and the stale `settled` is
  ignored.

### 8.3 The other standard scripts

| Script | Today | With events |
|---|---|---|
| `light` | polls `cycle.light_until` every 2 s | LED on at `cycle.measured`, off at `cycle.started` and `cycle.failed`. No lag, no polling |
| `c1` | polls `cycle.cycles` every 5 s, LED off via `after` | runs on `cycle.measured` (reads `cycle.fp1_emit1`); LED on-times via `pulse(..)` (HAL-timed) |
| `c2`–`c4` | poll `cycle.cycles` | run on `cycle.measured` |
| `c5`, `c6` | poll; dose after a recomputed pump-out time | dose on `cycle.dosed` with `pulse("uv", level, dose)` |
| `thermostat` | `every(30)`, reads `pump1.rate` | unchanged; the MPC term reads a `cycle.pump1` export (the pump 1 rate equivalent, legacy `Pump1.target`) |

---

## 9. Deadlines and failure policy

- Handlers become short by construction, and long physical processes are
  never inside a handler. TIMING-REVIEW recommendation 1 (overrun = warning,
  retry with back-off) is still worthwhile against HAL slowness, but no
  standard script depends on it.
- An event-triggered run has the `after` deadline (600 s). A tighter
  default, e.g. 60 s, is worth considering once all handlers are short.

---

## 10. Contract changes (need sign-off)

| Document / crate | Change |
|---|---|
| SCRIPTING.md §3, §5, §7, §11 | `event(..)`, `emit`, `emit_after`, `pump_run`, `pulse`, `ev` for events, limits, std-library table |
| SCRIPTING.md §4 | read-only `<resource>.running` / `last_*` variables; `runtime.gap`, `runtime.dt_reliable`, `runtime.pause_reason`; reserved event names `failed`, `stopped` |
| `chibio-api` `hal::Reactor` | `run_pump(.., tag: Option<u64>)`, `pulse(..)`, `wait_events(..)`, `HalEvent` |
| RPC.md §8 | events via long poll `wait_events` |
| SAFETY.md §2 | pulses (HAL-timed outputs) and completion semantics; timing (precise-timing branch) |
| STATE.md §5, §6 | checkpoint: event queues, last HAL `seq` and `instance_id`; completion records |

---

## 11. Decisions for the user

| # | Question | Proposal | Status |
|---|---|---|---|
| E-1 | Actuations from a handler: issued at run end (atomic with the run) or at once | at run end | **decided: at run end, for all effects including device-variable writes; `sleep` removed (implemented)** |
| E-2 | Scope of events | per reactor for v1; cross-reactor later via the supervisor | **decided: per reactor** |
| E-3 | Variable-change events | later (§7), not needed for the loop | **decided: later** |
| E-4 | Completion records always written | yes | **decided: yes** |
| E-5 | `pulse` for LEDs/UV in the HAL | yes (precise and safe on script failure) | **decided: yes** |
| E-6 | Settle | `emit_after(5, "settled")`; the cycle is split at the settle (§8.2) | **decided: yes** |
| E-8 | `cancel_event` | **decided: not needed** (dropped; stale events are filtered with `state`) | **decided** |
| E-7 | Event data | none. Information via `state`, exports and read-only `last_*` / `runtime.*` variables (§2, §3.3) | **decided: none** |
| + | D1–D7 of SCRIPT-SLEEPS.md §8 (cycle stretch policy, chemostat option, outflow rule, minimum mixing time M) | as proposed there | **open** |

## 12. Implementation order

1. HAL precise timing (in progress).
2. HAL: tags, completion ring buffer, `wait_events`, `pulse` (done);
   reactor-side event thread and conversion to `t_exp` (done).
3. Runtime: per-script event queues, `emit`, `emit_after`, `on(event(..))` (done), runtime
   events, persistence in checkpoints, limits.
4. Natives `pump_run` and `pulse` with `done` (done; completion records
   not yet).
5. Standard scripts per §8 (with the SCRIPT-SLEEPS decisions). Tests: 48 h
   simulations in turbidostat and chemostat, with nominal latency; checks
   that the stirrer is never on during pump-out, no measurement during
   dosing, data spacing = T, and doses as recorded = doses as requested
   (± the HAL bound).
6. Later: variable-change events.
