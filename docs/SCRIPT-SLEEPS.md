# Sleeps in the standard scripts: analysis and proposed restructuring

Status: **proposal for discussion, not implemented.** Nothing in `scripts/`,
the runtime or the HAL has been changed. §8 lists the decisions needed. The event design
in §6 is developed further in [EVENTS.md](EVENTS.md), which replaces it.

Rule used to judge each wait (the user's): *a sleep inside a handler is
legitimate only to separate physical actions, e.g. let the liquid settle
before a measurement. Long waits such as "pump 2 runs for a fraction of the
cycle" should not hold the handler open.*

Sources: `scripts/std/*.rhai`, `scripts/std/custom/*.rhai`,
docs/SCRIPTING.md, docs/TIMING-REVIEW.md §2.3 (T22, T23) and §4 item 1,
`crates/chibio-control/src/adapters/mod.rs` (`apply_pumps`), and legacy
`app.py` on `master` (`git show master:app.py`; line numbers below refer to
that file).

---

## 1. Summary

- The standard scripts contain **one real sleep that is not a settling
  wait**: `sleep(pump2.period * |p2| + 0.5)` at the end of `cycle`
  (`cycle.rhai:378`), 0.5–63.5 s. It is a line-for-line port of legacy
  `time.sleep(Pump2Ontime)` (`app.py:2225-2226`). Its purpose is physical:
  the stirrer must stay off while pump 2 pumps out. But the handler does
  nothing during the wait. The HAL already times the pump run
  (`run_pump(dir, |rate|·period)`). So the requirement is physical, but
  holding the handler for it is not. It should be a one-shot timer that
  switches the stirrer back on.
- The only other sleep, `sleep(5.0)` before the OD measurement
  (`cycle.rhai:345`, legacy `app.py:2172`), is a settling wait and is
  justified.
- All other blocking calls are the measurements themselves (OD, FP,
  temperatures). They take a few seconds and are not sleeps.
- The timing review's claim holds. It was reproduced on the host with
  `chibioctl script test` (§3). In chemostat mode the `cycle` script is
  `Failed` on its second cycle for `chemostat_p1` above about **0.17–0.18**
  with realistic measurement times, or above 0.195 with zero-latency
  measurements.
- While tracing this I found a **second deviation from legacy** that the
  restructuring must address. The adapter restarts a pump's slow-PWM cycle
  only when the rate or period *changes*. Legacy restarted it on every cycle.
  With a constant rate (chemostat always, the turbidostat whenever pump 1
  sits at its 0.02 cap or at 0), the pump's on-window drifts 3 s per cycle
  against the measurement (63 s pump period against the 60 s cycle). So
  pump 2 can run while the stirrer is back on, and pump 1 can run during
  settling and OD measurement (§2.3).
- Realistic doses are short (§4). At the paper's nominal 1 ml/s, a
  chemostat at D = 1/h needs 0.33 s of pump 1 per cycle. Every setting that
  overruns the cycle means D ≳ 30/h, which washes out any culture. In
  exactly that regime legacy stirred for only its 2.25 s spin-up per cycle.
  The real issue with realistic doses is precision: the HAL stops pumps on
  a 250 ms tick.
- Proposal (§5–§6): the cycle period is the measurement interval, and doses
  are validated to fit it (with a minimum mixing time). Pumps get one-shot
  runs. Scripts react to "pump finished" through a variable-change event
  (`pumpN.running`) instead of sleeping. If the HAL is late, the next
  measurement is deferred, not failed. Decisions: §8.

---

## 2. Every wait in the standard scripts

### 2.1 Table

Times: *nominal* = simulator with real-hardware operation latencies
(`chibio-sim` `nominal_latency`), see §3. `p2` = the pump 2 rate the cycle
just wrote. `pump2.period` defaults to 63 s (legacy `cycleTime × 1.05`).

| # | Where | Duration (as a function of the settings) | Why it is there | Legacy at the same point | Verdict |
|---|---|---|---|---|---|
| W1 | `cycle.rhai:343-345` `stir.level = 0; sleep(SETTLE_S)` | 5 s, fixed | let the liquid settle (stirrer off) before the OD reading | `SetOutputOn(M,'Stir',0)` + `time.sleep(5.0)`, `app.py:2171-2172` | **justified**: separates stirring from measuring |
| W2 | `cycle.rhai:346` `measure_od(4)` | ≈ 4.4 s nominal (4 readings, 0.25 s apart, in the HAL) | the measurement itself | `MeasureOD` ×4 with `time.sleep(0.25)` after each, `app.py:2183-2187` | measurement, not a sleep. The 0.25 s gaps are inside the HAL operation |
| W3 | `cycle.rhai:347` `read_temperatures()` | ms | measurement | `MeasureTemp` ×3, `app.py:2189-2191` | measurement |
| W4 | `cycle.rhai:348` `measure_fps()` | ≈ 0.9 s per enabled FP, ≤ 2.8 s for three (nominal) | measurement (AS7341 integration) | `MeasureFP(M)`, `app.py:2192`; integration wait `app.py:977` | measurement |
| W5 | `cycle.rhai:378` `sleep(pump2.period * abs(p2) + 0.5)` | `63·|p2| + 0.5` s. **off**: 0.5 s. **turbidostat**: p2 = 4·p1 + 0.07 with p1 ≤ 0.02, so ≤ 9.95 s; flush cycles (`n % 5 == 1`, p2 = 0.25) 16.25 s. **chemostat**: p2 = 4·`chemostat_p1` + 0.07, clamped to 1, so 4.9–63.5 s | keep the stirrer off while pump 2 pumps out (comment: "No stirring while pump2 pumps out"); stir back on afterwards | `Pump2Ontime = cycleTime·1.05·|Pump2.target|·ON + 0.5; time.sleep(Pump2Ontime)`, `app.py:2225-2226`, then `SetOutputOn(M,'Stir',1)`, `app.py:2228` | **requirement justified, sleep not**: the stirrer must be off during pump-out (physical), but the handler only waits for time to pass. The HAL ends the pump run by itself |
| W6 | `thermostat.rhai:178` `read_temperatures()` | ms | measurement | `MeasureTemp(M,'IR')`, `app.py:852` | measurement |
| W7 | `custom/c1.rhai:82,86` `on(after(g), "green_off")`, `on(after(rd), "red_off")` | `30·green`, `30·red` s (≤ 30 s) | LED on-time | `CustomLEDCycle`: `time.sleep(Value*30.0)` in its own thread, `app.py:1313` | already a timer |
| W8 | `custom/c5.rhai:59`, `c6.rhai:55` `on(after(pump2.period·|pump2.rate| + 0.5), "dose")` | as W5 | UV dose only after pump-out | `time.sleep(Pump2Ontime)`, `app.py:1251-1252` / `1276-1277` (the comment there is copied from the cycle and talks about stirring) | already a timer. Starts up to 5 s late (the program polls `cycle.cycles` every 5 s and recomputes the duration from `pump2.rate`) |
| W9 | `custom/c5.rhai:71`, `c6.rhai:67` `on(after(d), "uv_off")` | dose length, ≥ 30 s (`max_dose_s` caps it) | UV on-time | `time.sleep(Dose)`, `app.py:1269` / `1297` | already a timer |
| — | `light.rhai`, `custom/c2`–`c4` | — | no waits | `LightActuation` on at `app.py:2217`, off at `2293` after the end-of-cycle sleep | — |

### 2.2 Legacy waits that the port already removed

These were blocking waits in legacy. They no longer hold a script handler:

| Legacy | Where | Now |
|---|---|---|
| sleep out the rest of the 60 s cycle | `app.py:2284-2292` (`sleeptime = CycleTime − elapsed`; if negative: "Experiment Cycle Time is too short!!!" and the next cycle starts at once) | `every(60)`. **But** the runtime has no equivalent of "start late": a run longer than its period fails the script (T22) |
| stirrer spin-up 1.5 s + 0.75 s (+ 0.75 s above 0.8) inside `SetOutput('Stir')`, held by the cycle thread | `app.py:672-683` | done by the HAL (`hal-safety` spin-up steps); the script's write returns at once |
| pump on-time and off-time | `PumpModulation`, `app.py:810`, `825` | adapter + HAL `run_pump(dir, |rate|·period)` |
| thermostat period | `Thermostat`, `time.sleep(dt)`, `app.py:905` | `every(30)` |
| LED / UV on-times of the custom programs | `app.py:1269`, `1297`, `1313` | `after(..)` one-shots |

So W5 is the last place where a script sleeps through a slow physical
process that the HAL already times.

### 2.3 Finding: pump PWM phase drifts against the cycle

Legacy: `RegulateOD` ends with `SetOutputOn(M,'Pump1',1)` and
`SetOutputOn(M,'Pump2',1)` (`app.py:2051-2052`). This starts a new
`PumpModulation` thread every time (thread counter), so both pumps start a
fresh on-window right after each measurement, whether or not the rate
changed. The 63 s pump period (`cycleTime × 1.05`, `app.py:789`) is longer
than the cycle "to avoid too much chaos when you come back around to
pumping again". The second on-window of a period is never reached because
the next cycle restarts it first.

Rust adapter (`adapters/mod.rs`, `apply_pumps`): `changed = !(ps.rate ==
rate && ps.period == period)`. An unchanged rate does **not** restart the
cycle. The next run starts on the pump's own 63 s grid. Traced in the code
(not run). Consequences:

- **Chemostat**: pump 1's rate never changes, so its on-window drifts 3 s
  per cycle against the measurement and wraps around every 21 cycles. For
  part of the time it runs during settling and the OD reading. Legacy never
  added medium during a measurement for `p1 < 0.77`. Pump 2 changes only
  around the flush cycles (`n % 5 == 1` → 0.25, next cycle back to the
  normal rate), so it is restarted on cycles with `n % 5 ∈ {1, 2}` and lags
  3, 6, 9 s on the next three. The stirrer restarts (W5, computed from the
  write time) up to 9 s before pump 2 stops.
- **Turbidostat**: the same whenever pump 1 is pinned at its 0.02 cap (far
  above the target) or at 0, which is common.

The restructured script needs "start this pump's run now" anyway (§6.4), so
the fix belongs to the same change.

---

## 3. The timing review's claim, reproduced

Claim (TIMING-REVIEW §2.3, T22): in chemostat mode with `chemostat_p1` ≳ 0.17
the `cycle` handler sleeps longer than its 60 s deadline, and the script is
`Failed` for the rest of the run.

**Confirmed.** Host only, no device:

```sh
cargo build -p chibioctl
target/debug/chibioctl script test scripts/std/cycle.rhai --script-dir scripts \
    --sim 15m --init cycle.mode=chemostat --init cycle.chemostat_p1=<p>
```

| `chemostat_p1` | p2 | zero latency (`script test` as shipped) | nominal latency, no FP | nominal latency, FP1–3 on |
|---|---|---|---|---|
| 0.00, 0.10 | 0.07, 0.47 | ok | — | — |
| 0.15, 0.16 | 0.67, 0.71 | — | ok | ok |
| 0.17 | 0.75 | — | ok | ok |
| 0.18 | 0.79 | — | ok | **Failed** |
| 0.19 | 0.83 | ok | — | — |
| 0.20, 0.25, 0.5, 1.0 | 0.87, 1, 1, 1 | **Failed** | — | — |

The failure is always at t = 120 s: `event:script_failed {"error":"handler
'cycle' exceeded its deadline of 60 s","released":["stir","pump1","pump2"]}`.
The first cycle is a flush cycle (`n % 5 == 1`, p2 = 0.25, 16 s pump-out),
so cycle 2 (t = 60 s) is the first with the full chemostat pump-out. After
the failure: no stirring, no pumping, no OD for the rest of the run.

Handler time = settle + measurement + `63·p2 + 0.5`. The time from cycle
start to the record (settle + measurement) was 5.8 s with zero latency,
9.4 s nominal without FP and 12.2 s nominal with three FPs. With
`p2 = 4·p1 + 0.07` the thresholds are therefore p1 < 0.196 / 0.181 / 0.170,
which matches the table. The "nominal latency" columns used a throwaway
local edit of `crates/chibioctl/src/scripttest.rs` (`SimBuilder::…
.nominal_latency(true)`), reverted and not committed. A `--latency` flag on
`script test` would be useful; it is part of §9.

Even below the threshold the cycle hardly stirs in chemostat mode. At
p1 = 0.15 the stirrer is on for about 60 − 9.4 − 42.7 − 0.5 ≈ 7 s per cycle,
including the 2.25 s spin-up. That is legacy behaviour, but it is worth
knowing.

Legacy with the same setting: the cycle simply takes longer. Start to start
≈ settle 5 + measurement + `63·p2 + 0.5` + spin-up 2.25 s + bookkeeping, up
to ≈ 77 s for p2 = 1. It prints "Experiment Cycle Time is too short!!!" and
starts the next cycle at once (`app.py:2287-2292`).

---


## 4. How much pumping is actually needed

### 4.1 Flow rate and dilution rate

Chi.Bio's pumps run at "up to 1 mL s−1" (Steel et al. 2020, PLoS Biol
18:e3000794, Introduction). The paper's experiments use 20 ml and a 60 s
cycle. It gives no per-pump calibration and no dilution rates. The real
flow depends on the tubing and has **not been measured** for our
reactors. The numbers below assume 1 ml/s. If the flow is lower, the pump
times scale up by the same factor.

Legacy runs pump 1 for `63·p1` s per cycle (§2.3: one on-window per cycle).
At 1 ml/s and 60 cycles per hour, the volume and dilution rate are:

- volume per cycle = 63·p1 ml;
- dilution rate D = 3780·p1 / V per hour, which is **D ≈ 189·p1 per hour**
  at 20 ml.

| Setting | p1 | pump 1 per cycle | D at 20 ml | pump 2 per cycle (`4·p1 + 0.07`) |
|---|---|---|---|---|
| chemostat, D = 0.1/h | 0.0005 | 0.03 s | 0.1/h | 4.5 s |
| chemostat, D = 0.5/h | 0.0026 | 0.17 s | 0.5/h | 5.1 s |
| chemostat, D = 1/h | 0.0053 | 0.33 s | 1/h | 5.7 s |
| chemostat, D = 2/h | 0.0106 | 0.67 s | 2/h | 7.1 s |
| turbidostat maximum (cap 0.02) | 0.02 | 1.26 s | 3.8/h | 9.5 s |
| flush cycle (`n % 5 == 1`) | — | — | — | 15.8 s |
| chemostat_p1 = 0.17 (T22 threshold) | 0.17 | 10.7 s | **32/h** | 47.3 s |
| chemostat_p1 = 1 (option maximum) | 1 | 63 s | **189/h** | 63 s (clamped) |

Typical maximum growth rates are of the order of 0.5–2 per hour (E. coli in
rich medium at 37 °C is about 2/h). A chemostat above μmax washes out. So
**every chemostat setting that makes the cycle overrun means D ≳ 30/h** at
the nominal flow. Even if our pumps deliver only a quarter of the nominal
flow, that is still D ≳ 8/h. This is not a useful operating point. The
`chemostat_p1` option range [0, 1] is just a duty cycle with no physical
check.

The long pump-2 times in §2–3 have two sources:
1. **The outflow rule `p2 = 4·p1 + 0.07`.** The waste needle sets the
   volume. Pump 2 only has to remove what pump 1 added, so legacy runs it
   4× longer plus 4.4 s (0.07 × 63) per cycle. That margin covers flow
   differences between pumps and keeps the waste line clear. Above the
   needle it draws air, so the extra running costs nothing physically.
   With realistic doses this rule gives 4.5–9.5 s per cycle, and 15.8 s on
   flush cycles.
2. **Unrealistic chemostat settings** (table above).

**Answer to "are such long pump durations ever necessary": no, not for any
setting that keeps a culture alive at the nominal flow.** With realistic
settings the whole cycle needs at most settle 5 s + measurement ≤ 12 s +
pump-out ≤ 16.3 s ≈ 33 s, well inside 60 s. In turbidostat mode this holds
for every setting.

### 4.2 Stirring in legacy

The stirrer is off from the start of the cycle until 0.5 s after pump 2's
on-time. So legacy stirs for about 60 − (5 + ~6 + 63·p2 + 0.5) s per cycle,
including the 2.25 s spin-up:

- turbidostat (p2 ≤ 0.15): about 39–43 s;
- chemostat, p1 = 0.1 (p2 = 0.47): about 18 s;
- chemostat, p1 ≳ 0.17 (p2 ≳ 0.77): **nothing left**. The cycle stretches
  to about 75 s, and the only stirring is the 2.25 s spin-up burst
  (`app.py:672-683`) right before the next cycle switches the stirrer off
  again. The culture is effectively unstirred.

So the regime where the Rust script fails is one where legacy already did
something physically meaningless.

### 4.3 The real problem with realistic doses: short pulses

Realistic chemostat doses are **sub-second**. The HAL stops a pump in its
safety loop (`chibio-hal-core/src/threads.rs`, `safety_tick` = 250 ms):
`p.until <= now` is checked once per tick. So every run is 0–250 ms longer
than asked. For a 0.17 s dose (D = 0.5/h) that is up to +150 %, and it is
always an over-dose. Legacy timed runs with `time.sleep(Ontime)` and was
accurate to a few tens of ms (I2C write latency).

Options:
- **H1 (recommended):** the HAL stops each pump on its own deadline (a
  timed wait to `until` in the executor, or a dedicated timer), with the
  250 ms safety tick kept as the backstop. This is a HAL change with no
  contract change.
- **H2:** a minimum pulse length in the script. The script accumulates the
  requested volume and pumps once the sum reaches ≥ 1 s, so the culture is
  dosed every few cycles instead of every cycle. This is a deviation from
  legacy and coarser for the culture.
- **H3:** calibrate the flow per pump (ml/s) and express doses in ml, which
  is also needed for D (§5.2). This does not fix the tick error.

"Shorter, more frequent doses" are therefore not needed. Doses are already
short, and *precision* is the issue, not length. A cap is needed, but as
**option validation** (§5.2), not as a run-time truncation.

---

## 5. What defines the control cycle

### 5.1 Phases

One cycle consists of physical phases:

```
| settle 5 s | measure m | dose: pumps on, stirrer off  | mix: stirrer on (≥ M)  |
^ tick       stirrer off  pump 1 t1, pump 2 t2 (+0.5 s)    until the next tick
```

- **Cycle period T**: the measurement and control interval. It is a user
  option (legacy `Experiment.cycleTime`, 60 s). The regulation uses it, and
  its data spacing is what the user sees.
- **m**: 5.8–12 s depending on the FPs (§3). Fixed by the hardware.
- **t1, t2**: set by the regulation each cycle. Legacy: `t = 1.05·T·p`.
- **M**: a minimum mixing time. Legacy has none, which is how §4.2's "no
  stirring at all" comes about. Something like 15–20 s seems sensible; this
  is for the user to say.

Constraint: `5 + m + max(t1, t2) + 0.5 + M ≤ T`.

### 5.2 When the dose does not fit

| Policy | Behaviour | Pros | Cons |
|---|---|---|---|
| **P1 stretch** (legacy) | next cycle starts when dosing ends | dose always delivered | irregular data spacing; dose per hour changes with the stretch; no mixing (§4.2) |
| **P2 validate** | options that cannot fit are rejected: `chemostat_p1` gets a maximum derived from T, m and M (e.g. T = 60, m = 12, M = 20 → p2 ≤ 0.36 → `p1 ≤ 0.072`, D ≈ 13/h). Better: the chemostat option is **D (1/h)** and the script derives t1 from a per-pump flow calibration | fixed grid, physically meaningful option, problem caught at start | needs a flow calibration for D; a deviation from legacy's raw p1 |
| **P3 cap + carry** | at run time, pump 1 and pump 2 are scaled down together to fit; the remainder is carried to the next cycle; a warning if the carry keeps growing | fixed grid, average dose kept | more state; hides a bad setting unless warned |
| **P4 defer on overrun** | if a tick comes while dosing is still running (a HAL hiccup, a retry), the measurement starts when dosing ends: an event, not a sleep | robust, no failure | stretches only in rare cases |

**Recommendation: P2 + P4.** Validation makes stretching impossible for any
accepted setting; turbidostat settings always fit already. P4 is the
run-time safety net and replaces the failure that T22 causes today. P3 is
not needed once P2 holds, since the turbidostat's own cap (0.02) always
fits.

With one-shot doses (§6) the 63 s pump period and its drift (§2.3)
disappear: each cycle issues one run per pump, as legacy effectively did.
To keep legacy amounts, the dose stays `t = 1.05·T·p`; with D as the
option it is `t = D·V·T / (3600·flow)`.

---

## 6. Event-driven scripting

### 6.1 What is missing

Scripts can react only to time (`every`, `after`). So "pump 2 finished"
becomes "63·|p2| + 0.5 s later", which is a guess at what the HAL does. The
guess is wrong after a HAL re-apply, a clipped run, a stop on a fault, or
the PWM drift of §2.3. Physical processes end when the HAL says so. Scripts
should be able to wait for that without blocking.

### 6.2 Options

| | API | Pros | Cons |
|---|---|---|---|
| **E1 variable-change events** (recommended) | read-only raw variables `pumpN.running` (bool) and `pumpN.remaining` (s); `on(changed("pump2.running"), "h")`, with `ev.value`, `ev.old` | general: the same mechanism later serves `temp.ir`, `od`, `stir.spinning_up`, exports of other scripts (`cycle.cycles`, which the custom programs poll every 5 s today) and thresholds. SCRIPTING.md §3.1 already plans "variable changes, thresholds" | event semantics must be specified (below) |
| E2 dedicated events | `on(pump_done("pump2"), "h")` | simplest to explain | one mechanism per kind of event |
| E3 blocking wait | `wait_until(|| !pump2.running)` inside a handler | reads like legacy | the handler stays open: deadline problem again, and a restart cannot resume halfway through a function (Rhai has no continuations); events + `state` survive restarts |

### 6.3 Semantics for E1 (draft)

- **Source of `pumpN.running`**: the adapter. It issues `run_pump` and
  knows the HAL's deadline (start + duration). It sets `running = true` on
  success and `false` at the deadline, and confirms with the 2 s `info()`
  poll (`PumpRun.remaining`), which catches HAL restarts and emergency
  stops. Alternatively the HAL could return `until` from `run_pump`
  (`chibio-api` change).
- **Delivery**: like timers. Queued, run when the script is idle, in time
  order together with timers. Changes while the script is busy are
  coalesced: one event with the latest value and `ev.changes` (like
  `ev.missed`). Edge-triggered: an event fires only on a change.
- **Restart**: the runtime persists the last value delivered per
  subscription. On restore it fires once if the current value differs.
- **Failed run**: the event is consumed, like a timer tick. The periodic
  tick is the backstop, so a lost event cannot stop the cycle.
- **Scope**: any readable variable. `changed(name)` takes a string so it can
  be checked at load time.

### 6.4 One-shot pump runs

Together with E1, the cycle needs a non-blocking dose:
`pump_run("pump2", seconds, direction)`. The script must own the pump. The
run is bounded by `max_pump_run` (300 s) and stops on the HAL's timer.
Failure of the script releases the lease, which stops the pump. Each run is
recorded with seconds, and later ml, which is better data than a rate.
`pumpN.rate` / `period` (slow PWM) stays for manual and continuous use.

Knock-on change: the thermostat's MPC term reads `pump1.rate`. It would
read the cycle's export instead (`cycle.pump1`, the same value, legacy
`Pump1.target`).

A blocking `run_pump(duration)` would only move the sleep, so it is not
proposed.

### 6.5 The cycle with events (sketch)

```rhai
on(every(PERIOD), "tick");
on(changed("pump2.running"), "pump2_changed");
state.phase = "idle";          // "idle" | "dosing"
state.tick_pending = false;

fn tick(ev) {
    if state.phase != "idle" {          // P4: dosing still running
        state.tick_pending = true;      // measure when it ends
        log_warn("cycle overrun: measurement deferred until pump-out ends");
        return;
    }
    run_cycle();
}

fn run_cycle() {
    state.tick_pending = false;
    stir.level = 0.0;
    sleep(SETTLE_S);                    // physical: let the liquid settle
    // measure, regulate (dt from now() - state.last_t), record ... unchanged
    pump_run("pump1", t1, dir1);        // one dose per cycle
    pump_run("pump2", t2, dir2);
    state.phase = "dosing";
    on(after(t2 + 0.5 + 10.0), "dosing_timeout");   // backstop if no event comes
    if t2 == 0.0 { on(after(0.5), "end_dosing"); }
}

fn pump2_changed(ev) {
    if !ev.value && state.phase == "dosing" { on(after(0.5), "end_dosing"); }  // legacy +0.5 s
}
fn dosing_timeout(ev) { if state.phase == "dosing" { log_warn("no pump2 stop seen"); end_dosing(ev); } }

fn end_dosing(ev) {
    if state.phase != "dosing" { return; }
    state.phase = "idle";
    if state.tick_pending { run_cycle(); } else { restore_stir(); }   // P4
}
```

Every handler holds only the settle and the measurement, ≤ about 17 s. The
cycle never fails for timing reasons. Stretching happens only through P4,
and only when the HAL is late.

**Interim without E1:** the same structure works with
`on(after(t2 + 0.5), "end_dosing")` in place of the event. It still needs
`pump_run` (or the "every write restarts the PWM" fix) so the run starts
when the script thinks it does.

---

## 7. Consequences for deadlines and the timing review's recommendation 1

- With §6.5 the longest handler is settle + measurement (≤ about 17 s), for
  every setting. The `every` deadline becomes the "wedged" detector it was
  meant to be.
- The review's **interim fallback** (cap the pump-2 wait so the handler
  fits) should not be done. It truncates the stirrer-off window while pump 2
  still runs. P2 removes the cause.
- The review's **policy change** (overrun = warning + skipped ticks, wedge
  detection per native call, retry with back-off, T23) is still worth doing
  for HAL slowness and pauses, but is no longer urgent for the standard
  scripts. P4 is the script-level version of "overrun = warning".
- SCRIPTING.md gets a rule for script authors: *sleep only to separate
  physical actions inside one handler (settling); start timed processes and
  react to their end with events or `after`; never sleep through them.*

---

## 8. Decisions for the user

| # | Question | Options (recommended first) |
|---|---|---|
| D1 | What happens when a dose does not fit the cycle | P2 validate + P4 defer on overrun · P1 stretch (legacy) · P3 cap + carry — **decided: defer** (the cycle runs on a 5 s tick and starts only after the previous one has ended; no validation; EVENTS.md §6) |
| D2 | Chemostat option | keep `chemostat_p1` with a computed maximum (≈ 0.07 at T = 60 s) · dilution rate D (1/h) with per-pump flow calibration |
| D3 | Outflow rule `4·p1 + 0.07`, flush 0.25 every 5 cycles | keep (costs ≤ 16 s per cycle with realistic doses) · reduce |
| D4 | Minimum mixing time M per cycle | e.g. 20 s · none (legacy) — **decided: option `min_mix_s`, default 20 s** |
| D5 | Short-dose precision | H1 precise pump stops in the HAL · H2 minimum pulse with accumulation |
| D6 | Event API | E1 variable-change events + `pumpN.running` + `pump_run` · E2 dedicated pump events · interim with computed timers only |
| D7 | Light window in a deferred cycle | match legacy (on until the next measurement) · nominal period end |

Facts needed:
- the **measured flow** of each pump at full drive (ml/s), with tubing
  connected (e.g. 30 s into a measuring cylinder). This must be done by the
  user; under the device rules pumps run only a few seconds with tubing
  unconnected;
- what chemostat dilution rates the lab actually uses.

## 9. Implementation order (after agreement)

1. H1: precise pump stops in the HAL (+ test: a 0.2 s run stops within
   ±20 ms on the simulator's clock).
2. Runtime: `pump_run`, then `pumpN.running` / `remaining` and `changed()`
   events (E1), with the SCRIPTING.md contract update (sign-off).
3. `cycle.rhai` per §6.5 with the chosen D1–D4; the thermostat reads
   `cycle.pump1`; `c5`/`c6` start their dose on the pump-2 stop event
   instead of recomputing it.
4. Tests on the host: 48 h simulations for turbidostat and chemostat (with
   the D2 limits), FP on/off, nominal latency (`script test --latency`).
   Check: no failure; stirrer never on while pump 2 runs; no measurement
   during dosing; data spacing = T.
