# Events for scripts and the HAL, and the event-driven control loop

Status: **implemented.** This is the design record: why scripts are
event-driven, what was decided, and how the standard control loop uses it.
The script-facing reference is SCRIPTING.md (§3.3 no `sleep`, §3.4
transactional runs, §3.6 named events, §5.1 timed actions); the HAL side is
RPC.md §3a and SAFETY.md §2. It replaces §6 of
[SCRIPT-SLEEPS.md](SCRIPT-SLEEPS.md), whose open decisions D1–D7 still
apply.

---

## 1. Why

Scripts used to react only to time (`every`, `after`). Physical processes
such as a pump run or an LED pulse are timed by the HAL, but scripts could
not see when they ended, so they slept through them (the `cycle` script's
pump-out sleep, which failed the script on a legal setting, TIMING-REVIEW
T22) or guessed the end time. Scripts that depended on each other polled
exported variables every 2–5 s (`light` and the custom programs polled
`cycle.light_until` / `cycle.cycles`), which added lag and coupled them to
the cycle's internals.

Principles:
1. **Start, then react.** A script starts a timed physical process
   (`pump_run`, `pulse`) and handles its end as an event. Waits between
   physical actions (settling before a measurement) are one-shots
   (`on(after(..))`). There is no `sleep`: scripts are written in
   continuation style.
2. **Scripts talk through events.** A script broadcasts what happened
   (`cycle.measured`), and others react. Exported variables remain for
   state ("current OD"); events are for occurrences ("a measurement just
   finished").
3. **Same guarantees as timers.** Handlers of one script never overlap.
   Delivery is in time order. All effects of a run apply only when it
   succeeds.
4. **Event chains start at a timer and are finite.** A script must not
   depend on a chain of events to keep itself running: every chain starts
   at an `every` timer and ends. Events can be lost in rare cases (a
   reactor process restart loses completions of actions in flight); the
   next timer tick then starts over. Example: if `cycle.pumpout_done` is
   lost, the stirrer stays off until the next cycle.

---

## 2. Events

An event is a name `<source>.<name>` (e.g. `cycle.measured`,
`cycle.pumpout_done`) and the experiment time at which it occurred. Two
kinds:
- **Script events**, from `emit(name)` / `emit_after(d, name)`, named after
  the emitting script.
- **Completion events** of `pump_run` / `pulse` calls with a `done` name,
  emitted on behalf of the script that started the action, so also named
  after it. `time` is when the HAL actually stopped it.

**Events carry no data** (E-7). Information travels the usual ways: a
script keeps its own in `state` and publishes what others need as exported
variables. A subscriber reads current values when its handler runs, not a
snapshot from when the event occurred: an export can have changed if the
emitter ran again in between (a subscriber lagging a whole 60 s cycle). A
subscriber that cares checks a counter the emitter exports
(`cycle.cycles`). If a handler ever needs details of a completion, `ev.reason`
/ `ev.ran` on the `done` event would be the way to add them.

Scope: one reactor (E-2). Every script of the reactor can subscribe to
every event of that reactor.

---

## 3. Script API (summary; reference in SCRIPTING.md)

```rhai
on(event("cycle.measured"), "handle_measured");      // top level, full name
emit("measured");                                     // in a handler → "cycle.measured" from `cycle`
emit_after(5.0, "settled");                           // occurs 5 s after the call
pump_run("pump2", 5.7, #{ dir: 1, done: "pumpout_done" });   // HAL-timed
pulse("led_d", 0.1, 12.0, #{ done: "green_done" });          // HAL-timed
```

- **All effects of a run apply when it returns successfully** (E-1):
  device-variable writes, `state`, one-shots, `record()` rows, emitted
  events and timed actions, in call order. A failed run has no effects.
  Design rule: measurements first, effects last; a step that must happen
  before a measurement ends the handler (and continues in a one-shot).
- `emit_after` / one-shots are timed by the runtime (ms). A physical on/off
  whose length matters (a dose, a light pulse) uses `pump_run` / `pulse`,
  timed by the HAL.
- `pump_run` / `pulse` need the resource's rate / level to be 0, so the
  slow pump PWM and the output reconciliation leave it alone. A new action
  on the same resource replaces the running one.
- An action that ends early (`stopped`, `lease_lost`, `fault`, HAL restart)
  is a warning in the script's log; one the HAL rejects is an error there.
  Either way the `done` event comes, so the chain continues. There are no
  completion variables or records (decided: over-engineered; nothing
  needs them).
- No cancel (E-8): a receiver that may get a stale event checks `state`
  (a phase or cycle number).
- `failed` and `stopped` are reserved event names.

---

## 4. Delivery

- **One queue per script** for timers and events, run in order of
  occurrence. A handler is never interrupted; an event arriving during a
  run waits.
- **Exactly once within a process.** Each queued event triggers one run of
  each subscribed handler. A failed run consumes its event, like a timer
  tick (no retry). A failed script receives no events.
- **No coalescing**: events are discrete facts.
- **Limits:** ≤ 100 `emit` / action calls per run (else a run error);
  ≤ 1000 queued events per script (on overflow the oldest is dropped with a
  warning); delays ≤ 86 400 s.
- **Persistence:** queued and delayed events are saved with the timers and
  delivered after a restart, at once if their time has passed. Timed
  actions in flight are not saved: after a reactor process restart their
  completions are not delivered (the HAL still stops them on time). This is
  why principle 4 holds.

---

## 5. HAL side (implemented)

- `run_pump` and `pulse` (LEDs, UV, laser; `0 < duration ≤ max_pulse`,
  3600 s) take an optional `tag`. The HAL switches the resource off at the
  deadline with its own wake-up (precise timing) and records the end in a
  ring buffer per device (1024 entries):
  `ActionCompletion { seq, tag, action, requested, ran, age, reason }`,
  `reason` = `completed | replaced | stopped | lease_lost | fault`.
- `wait_events(after_seq, max_wait ≤ 30 s)`: a long poll returning the
  completions after `after_seq`, with the HAL's `instance_id` and a
  `truncated` flag. The reactor process runs one thread for it; it converts
  `stopped = reply_received − age` to experiment time.
- **HAL restart** (`instance_id` changed): the HAL switched everything off,
  so the reactor ends every action it had in flight (warning
  `hal_restart`, `done` event). Actions are never re-issued: a dose is never
  repeated automatically.
- **Lease loss:** if the owning script fails, its lease is released and the
  HAL stops its pumps and pulses; the completions are not delivered, since
  the script is `Failed`.

---

## 6. The control loop

The cycle is the measurement and control interval, normally 60 s, in
phases:

```
| settle 5 s      | measure        | pump-out (pump2), stirrer off | mix: stirrer on (≥ min_mix_s) |
^ start                            ^ cycle.measured                 ^ cycle.pumped_out
  cycle.started                                                       (0.5 s after pump2's completion)
```

`cycle.rhai`:
- `handle_tick` (every 5 s) starts a cycle when the previous one has ended
  (`state.cycle_ended`), 60 s have passed since the previous start, and the
  culture has been stirred for `min_mix_s` (default 20 s) since the last
  pump-out. Otherwise the cycle is delayed (logged once, with the reason).
  Normally (turbidostat: pump-out ≤ 16 s) it starts every 60 s, as in
  legacy; a long pump-out (chemostat with a high `chemostat_p1`) delays the
  next cycle instead of overlapping it, so there is never a measurement or
  stirring during a pump-out (SCRIPT-SLEEPS.md D1).
- Start: stirrer off, `emit("started")`, one-shot `handle_settled` after
  5 s (legacy `sleep(5.0)`).
- `handle_settled`: measure OD, temperatures, FPs; regulate (dt = time
  since the previous start); set `pump1.rate` (slow PWM, continuous, as
  legacy); export and record; `emit("measured")`; start pump2 as one timed
  run of `|p2| · pump2.period` with `done: "pumpout_done"` (or, with
  nothing to pump, a 0.5 s one-shot).
- `handle_pumpout_done`: one-shot `handle_pumped_out` after 0.5 s (legacy).
- `handle_pumped_out`: `emit("pumped_out")`; stirrer back on; the cycle
  has ended.
- `state.cycle_ended` is the expected end of the running cycle plus 2 s of
  slack (0 once it has ended). If it passes without the cycle ending (a
  lost completion, a failed handler), the next cycle starts anyway: the
  chain needs nothing but the tick to keep going.

The other standard scripts:

| Script | Reacts to | Does |
|---|---|---|
| `light` | `cycle.measured`, `cycle.started`, 2 s tick | LED on after the measurement, off at the next cycle's start or after 60 s |
| `c1` | `cycle.measured` | LED pulses via `pulse` |
| `c2`–`c4` | `cycle.measured` | their programs, reading the cycle's exports |
| `c5`, `c6` | `cycle.pumped_out` | UV doses via `pulse(.., #{ done: "dose_done" })` |
| `thermostat` | `every(30)` | unchanged |

Handlers are short by construction: the longest is the measurement
(`handle_settled`, ≈ 4–7 s); everything else takes milliseconds. The
handler deadlines are then "wedged" detectors, as intended.

---

## 7. Decisions

| # | Question | Decision |
|---|---|---|
| E-1 | When a handler's effects apply | at successful return, for all effects including device-variable writes; `sleep` removed |
| E-2 | Scope of events | per reactor |
| E-4 | Completion records | none (no completion variables either); early ends are log warnings |
| E-5 | `pulse` for LEDs / UV in the HAL | yes (precise, and safe on script failure) |
| E-6 | Settle | a one-shot after the stirrer-off; the cycle is split at the settle |
| E-7 | Event data | none |
| E-8 | `cancel_event` | not needed |
| — | Event chains | start at a timer and are finite (§1, principle 4) |
| — | Runtime events (`runtime.resumed`, `<script>.failed`, …), variable-change events | not needed now; not planned |
| D1 | A dose that does not fit the cycle | the next cycle waits until the previous one has ended (5 s tick with start conditions, §6); no validation of settings |
| D4 | Minimum mixing time | `min_mix_s` option, default 20 s |
| + | D2, D3, D5–D7 of SCRIPT-SLEEPS.md §8 (chemostat option, outflow rule, short-dose precision, light window) | **open** |
