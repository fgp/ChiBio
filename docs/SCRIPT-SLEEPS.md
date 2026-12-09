# Sleeps in the standard scripts: analysis and proposed restructuring

Status: **proposal, not implemented.** Nothing in `scripts/` or the runtime
has been changed. The changes in §4 need the user's decision on the points
marked **Decision**.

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
- Proposal (§4): the `cycle` handler holds only *settle + measure*, about
  12 s at most whatever the settings. Pump-out ends with an `after` timer.
  If the next tick comes while pump 2 is still running, the next measurement
  is deferred with an `after` timer, not with a sleep. This reproduces
  legacy's stretched cycle without a long-running handler. It needs one
  runtime change: a pump write restarts the PWM cycle even if the value is
  unchanged (legacy semantics).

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

The restructured script needs "start this pump's run now" anyway (§4), so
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
`script test` would be useful; it is listed in §5.

Even below the threshold the cycle hardly stirs in chemostat mode. At
p1 = 0.15 the stirrer is on for about 60 − 9.4 − 42.7 − 0.5 ≈ 7 s per cycle,
including the 2.25 s spin-up. That is legacy behaviour, but it is worth
knowing.

Legacy with the same setting: the cycle simply takes longer. Start to start
≈ settle 5 + measurement + `63·p2 + 0.5` + spin-up 2.25 s + bookkeeping, up
to ≈ 77 s for p2 = 1. It prints "Experiment Cycle Time is too short!!!" and
starts the next cycle at once (`app.py:2287-2292`).

---

## 4. Proposed restructuring

### 4.1 Principle

A handler holds only waits that separate physical actions *within the
handler's own work*: the 5 s settle between "stirrer off" and "measure".
Anything that only waits for a timed process to end (a pump run, an LED or
UV on-time) is a one-shot `after` timer that does the next action
(stirrer on, UV off). Measurements stay blocking calls: they are the work.

### 4.2 `cycle.rhai` (recommended: option A, "elastic, timer-driven")

Sketch (names provisional; regulation, FP and record code unchanged):

```rhai
on(every(PERIOD), "tick");

state.out_until = 0.0;     // experiment time until which pump 2 pumps out:
                           // stirrer off, no measurement
state.deferred = false;    // a "late" one-shot is pending
state.last_t = -1.0;       // experiment time of the previous measurement

export("pumpout_until", #{ default: 0.0, unit: "s",
    description: "experiment time at which the current pump-out ends" });

fn tick(ev) {
    if now() < state.out_until {
        // Pump-out of the previous cycle still running (p2 large): measure
        // when it ends, as legacy's stretched cycle did. No sleep.
        if !state.deferred {
            state.deferred = true;
            on(after(state.out_until - now()), "late");
        }
        return;
    }
    run_cycle(ev);
}

fn late(ev) {
    state.deferred = false;
    run_cycle(ev);
}

fn run_cycle(ev) {
    stir.level = 0.0;
    sleep(SETTLE_S);                         // physical: let the liquid settle
    // ... measure_od / read_temperatures / measure_fps (unchanged) ...
    // ... regulate_step with dt = now() - state.last_t (see below) ...
    pump1.rate = p1;                         // must restart the PWM cycle now (G1)
    pump2.rate = p2;
    // ... light_until, cycles, record (unchanged) ...
    let out = pump2.period * p2.abs() + 0.5; // legacy Pump2Ontime
    state.out_until = now() + out;
    cycle.pumpout_until = state.out_until;
    on(after(out), "stir_on");               // no stirring while pump 2 pumps out
}

fn stir_on(ev) {
    // A later cycle may have started a new pump-out: then this one-shot is stale.
    if now() >= state.out_until - 0.001 { restore_stir(); }
}
```

Properties:

- **Handler time** = settle + measurement ≈ 6–12 s (nominal), whatever the
  options. `tick`, `late` and `stir_on` take milliseconds. The 60 s deadline
  is never close, and the T22 failure cannot occur for any legal setting.
- **Same physical sequence as legacy**: stirrer off → 5 s → measure → pumps
  start together → stirrer off until `63·|p2| + 0.5` s after the pump write
  → stirrer on. No measurement while pump 2 runs.
- **Cycle timing**:
  - for `63·|p2| + 0.5 ≤ 60 − (settle + measurement)` (all turbidostat
    settings, chemostat p1 ≲ 0.17): identical to today, a 60 s grid;
  - above that, the tick that finds pump-out still running defers the
    measurement to its end. Start to start is then ≈ settle + measurement +
    `63·|p2| + 0.5` (≈ 75 s for p2 = 1), the same stretching as legacy (≈ 77
    s; legacy also had the 2.25 s spin-up and bookkeeping in between).
    Ticks that fall inside the pump-out are absorbed (`state.deferred`).
- **Failure behaviour**: if a run fails (measurement error), its one-shots
  are discarded (SCRIPTING §10), but the `catch` already restores the
  stirrer and stops the pumps, and the next `every` tick starts a new cycle.
  So a broken chain cannot stop the cycle. That is why the `every` tick stays
  and the cycle does not chain itself with `after` only.
- **`ev.dt`**: `run_cycle` is entered from two handlers (`tick`, `late`), and
  `ev.dt` is per handler. So the time since the previous measurement must come
  from `now() − state.last_t`, treated as unknown when `!ev.dt_reliable`,
  `state.last_t < 0`, or the gap is > 3 periods. This is the same rule as
  today; only the source changes. The characterisation vectors are not
  affected: `regulate_od` still gets a `dt`.

**Decision D1: what happens when pump-out outlasts the cycle (chemostat
p1 ≳ 0.17).**
- *A (recommended)*: defer the next measurement until pump-out ends, as
  above. The cycle stretches as in legacy. Deviation from legacy: no 2.25 s
  stirrer spin-up blip between the end of pump-out and the next settle
  (legacy switched the stirrer on and, with `sleeptime = 0`, off again at
  once).
- *C (simpler)*: a strict 60 s grid. The tick always measures, and the
  previous pump-out may still run during settling and OD measurement. The
  new write restarts pump 2, which cuts the previous run short at about
  48 s per cycle. Deviation: OD is measured during outflow; outflow per
  cycle is lower than requested. Legacy never did either.
- *B (rejected)*: cap `p2` or the wait so the handler fits (the review's
  interim fallback). Capping the wait alone leaves pump 2 running while the
  stirrer is on; capping `p2` reduces outflow below what the chemostat
  setting asks for. Both deviate from legacy without need.

**Decision D2: pump PWM restart per cycle.** Legacy restarted both pumps'
on-window after every measurement (§2.3). The proposal assumes the same
(G1 below). Without G1, option A is still correct for the stirrer if
`stir_on` uses the HAL's actual pump state (G2), but pump 1 would still dose
during measurements in chemostat mode.

### 4.3 Custom programs `c5`, `c6`

They already use timers. Proposed small change: start the dose at
`cycle.pumpout_until` (`on(after(max(0, cycle.pumpout_until − now())),
"dose")`) instead of recomputing `pump2.period · |pump2.rate| + 0.5` after a
poll delay of up to 5 s. This removes the extra 0–5 s and stays correct when
the cycle stretches. No legacy deviation: legacy also waited for the
cycle's pump-out time.

### 4.4 `thermostat`, `light`, `c1`–`c4`

No change. They contain no sleeps. `light` keeps its LED on until
`cycle.light_until = ev.scheduled + PERIOD`. With option A and a stretched
cycle, the light goes off at the nominal period end, while legacy kept it on
until the stretched cycle ended (`app.py:2293`). Setting `light_until` to the
expected start of the next measurement (`max(scheduled + PERIOD,
out_until)`) would match legacy. **Decision D3** (minor): match legacy here,
yes or no.

---

## 5. What the scripting API lacks

| # | Gap | Needed for | Proposal | Contract change? |
|---|---|---|---|---|
| G1 | **Restart a pump's PWM cycle now.** A write of an unchanged `pumpN.rate` is a no-op in the adapter | legacy dosing phase (D2, §2.3) | every *write* of `pumpN.rate` restarts the cycle at once, even with the same value. The store passes a per-variable write sequence number to the adapter, which compares it instead of the value. Alternative: a native `pump_restart("pump2")` | yes: SCRIPTING.md §4.2 wording ("writing a new rate restarts" → "every write restarts"). Needs sign-off |
| G2 | **Read the actual pump state** (`running_until`), e.g. `pump2.busy_until` (experiment time, read-only, from the HAL's `PumpRun`) | `stir_on` / deferral based on what the HAL does (a pump re-applied after a HAL restart, a clipped run), not on a recomputed 63·|p2| | read-only raw variable filled by the adapter | yes (new variable). Nice to have |
| G3 | non-blocking single pump run `run_pump(ns, dir, s)` | — | **not needed**: rate/period + G1 express the legacy behaviour. A blocking `run_pump` would only move the sleep | — |
| G4 | cancel a pending one-shot | stale `stir_on` | **not needed**: the `out_until` check makes stale one-shots harmless | — |
| G5 | `script test --latency` (nominal HAL latencies) | realistic deadline tests on the host | a flag that sets `SimBuilder::nominal_latency(true)` (used for §3 as a throwaway edit) | no (tooling) |

---

## 6. Consequences for deadlines and the timing review's recommendation 1

- With §4.2 the longest standard handler is the cycle's settle +
  measurement, ≈ 12 s nominal, independent of the options. Every other
  handler takes milliseconds or one temperature read. The `every(p)`
  deadline then acts as the "wedged" detector it was meant to be, with a
  5× margin for the cycle and much more for the others.
- Recommendation 1's **interim fallback** ("cap the pump2 wait so the
  handler fits") should **not** be done. It is option B above and changes
  the physical sequence. The restructuring removes the cause instead.
- Recommendation 1's **policy change** (overrun = warning plus skipped
  ticks; "wedged" detected per native call; retry with back-off instead of
  terminal `Failed`, T23) is still worth doing, but it is no longer needed
  for the standard scripts to work. A slow HAL can still push a run over its
  deadline: a `measure_od(16)` (≈ 23 s) during a HAL hiccup, or a pause
  overlapping a run (TIMING-REVIEW §2.3, second detail). A lower priority is
  reasonable.
- Script authors get a clearer rule for SCRIPTING.md §11 notes: *sleep only
  to separate physical actions inside one handler (settling); end timed
  processes with `after`; if the next periodic run must wait for a physical
  process, defer it with `after` rather than sleeping in it.*

---

## 7. Implementation plan (after agreement)

1. G1 in the store/adapter (+ adapter test: an unchanged rate written again
   restarts the run). SCRIPTING.md §4.2 wording.
2. `cycle.rhai` per §4.2 with the chosen D1/D3. Keep `regulate_od` /
   `zigzag_step` unchanged so the fixture replays still apply.
3. `c5`, `c6`: start the dose from `cycle.pumpout_until`.
4. Tests (host): `std_scripts.rs` 48 h simulation in chemostat mode with
   `chemostat_p1` ∈ {0, 0.17, 0.25, 1.0}, FP on and off, with nominal
   latency: no failure; stirrer never on while pump 2 runs; no measurement
   while either pump runs (needs the sim's pump state); start-to-start
   times as in §4.2. `script test --latency` (G5).
5. Optional: G2.
