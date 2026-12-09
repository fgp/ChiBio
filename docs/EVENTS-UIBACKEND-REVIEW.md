# Review: event refactoring (Part A) and docs/UI-BACKEND.md (Part B)

Reviewed on `rust` at 21d41bd (`git diff da432a1 c431a1e` for Part A). Read only; nothing was
changed on any branch. Host tests ran in a temporary worktree (removed again); the device was not
touched.

**How this was checked**

- Part A, reactor side (`chibio-control` runtime, adapters, std scripts): read by me in full.
- Part A, HAL side (`chibio-hal-core`, RPC plumbing): read by a sub-review; I re-read the lines
  behind every finding I list as SERIOUS (A4) and the interlock code.
- `cargo test --workspace` on 21d41bd: all green (0 failures).
- A1, A2 and A3 were each reproduced with a throw-away test in the temporary worktree; the fixes
  for A1 and A2 were applied there and re-tested. Those tests and fixes are not in the repository.
- Part B is a document review against the code, STATE.md, the schema and UI-REDESIGN.md
  (`rust-newui`, 7ff90a7).

Paths are relative to the repository root.

---


> **Status (2026-12-09):** A1, A2, A4 fixed as proposed (A2: the cycle always
> uses `ev.now`). A3 fixed differently (user): blind runs use only the
> decaying integral, no MPC term, so the duty reaches 0 within 50 runs.
> B-S1 and B-S3 rejected by the user; B-S2 adopted. Minor findings open.

## Part A: SERIOUS

### A1. AB-BA deadlock between a commit with `emit` and the status RPC (reproduced)

- **Where:** `crates/chibio-control/src/runtime/host.rs`, `run_handler` (publish loop, line ~1106)
  against `ScriptHost::status()` (line ~670).
- **What:** a run that emitted events takes the `timers` lock of every script and then calls
  `target.failed()`, which locks `Slot.status`. `status()` locks `Slot.status` and then
  `Slot.timers`. That is the reverse order the file header forbids ("an AB-BA deadlock froze the
  reactor process otherwise").
- **Reproduction:** one script emitting three events per second of virtual time, three threads
  calling `host.status()`: frozen within a few thousand commits.
- **Consequence:**
  - The emitting script thread holds every script's `timers` lock, so every script stops,
    including the thermostat.
  - The monitor thread blocks on the same `status` lock, so nothing is ever marked `Failed`.
  - The scripts stay "healthy", so the adapters keep renewing the lease and the heater TTL: the
    heater stays at its last duty with nobody regulating. The only remaining bound is the HAL
    over-temperature trip.
  - The status RPC hangs, and with it the lifecycle operations queued behind it.
  - The standard run emits 3 events per cycle and the web polls status about once a second, so on
    a multi-day run this will happen.
- **Fix (tested):** read the failed flags before taking the timers locks.
  ```rust
  let publish = !effects.emits.is_empty() && me.is_some();
  let failed: Vec<bool> =
      if publish { all.iter().map(|s| s.failed()).collect() } else { Vec::new() };
  let mut ts = ...;                      // as before
  ...
  if failed[k] { continue; }             // instead of target.failed()
  ```
  With it, 20 000 commits against 3.8 million `status()` calls ran without a hang. Add the stress
  test to `runtime/tests/concurrency.rs`.

### A2. The cycle starts twice after a pause or downtime longer than about 65 s (reproduced)

- **Where:** `scripts/std/cycle.rhai`, `handle_tick`: `let t = ev.scheduled;`.
- **What:** after a pause (device absent or faulted, HAL down) or a restart with a known gap, the
  first tick runs once with `ev.scheduled` = its old due time.
  - If that tick is a cycle start, `start_cycle(t)` stores the old time in `state.start_t` and
    sets `state.cycle_ended = t + 67`, which is already in the past.
  - The next tick, at most 5 s later, sees "60 s since the last start, previous cycle ended" and
    starts the same cycle number again.
- **Reproduction:** `cycle` alone on the simulator, pause at t = 57 s for 120 s, resume: two
  measurement rows within 50 s (expected one).
- **Consequence:**
  - Two `handle_settled` runs about 5 s apart. The second measures while pump2 is running.
  - It restarts the pump2 run. The replaced run's completion still emits `pumpout_done`, so the
    stirrer comes back on during the pump-out.
  - `p1_hist`, the regulation step and `cycle.measured` happen twice, so c2–c4 integrate twice.
  - The first of the two regulates with `dt` = 60 s although the real gap was the whole outage.
  - It needs the outage to begin in the 5 s before a cycle start (about 1 in 12 outages, more
    often while a cycle is being delayed).
- **Fix (tested):**
  ```rhai
  let t = if ev.missed > 0 { ev.now } else { ev.scheduled };
  ```
  All `std_scripts` tests pass with it, and the reproduction then gives one cycle. Add the
  pause/resume test.

### A3. Thermostat "flies blind" without a bound: the MPC term never decays (reproduced)

- **Where:** `scripts/std/thermostat.rhai`, `blind_step` and the `!ok` branch of `handle_tick`.
- **What:** with no usable IR reading the duty is `I + MPC`. Only `I` decays (0.02 per run, so up
  to 25 min from 1.0). `MPC = 2.5 · (last IR − external) · pump1.rate` stays for as long as the
  cycle doses. The script header says a long fault "ramps the heater down"; with pumping it does
  not.
- **Reproduction:** target 34 °C, `pump1.rate` 0.02, IR thermometer failing: duty stays at 0.38
  for 3 h (the test stopped there), `ir_faults` = 360.
- **Why it matters now:** the HAL no longer trips on missing readings, and with no good reads it
  cannot trip on over-temperature either. A dead IR thermometer on an otherwise healthy reactor
  therefore leaves the heater on at a feed-forward guess indefinitely. Nothing bounds it: the TTL
  and the lease are renewed because the script is healthy. Before 4cd722f the HAL locked the
  heater after 6 s without a good read.
- **Fix:** bound the blind flight in the script, e.g.
  ```rhai
  const BLIND_MAX_RUNS = 10;   // 5 min
  ...
  if have_last && state.faults <= BLIND_MAX_RUNS {
      let b = blind_step(bi); state.integral = b.integral; duty = b.duty;
  }                             // else duty stays 0.0
  ```
  and log the warning on the 1st run and when the heater is switched off, not every 30 s. Extend
  `thermostat_flies_blind_while_the_ir_thermometer_fails` with pumping (`cycle` attached or
  `pump1.rate` set); today it runs the thermostat alone, where MPC is 0.
- This keeps the signed-off "fly blind" design and only gives it the end its header promises.
  The number of runs is the user's call.

### A4. A UV pulse on a slot whose off cannot be confirmed may stay on for up to 3600 s

- **Where:** `crates/chibio-hal-core/src/state.rs`, `hazard_of` (line ~278).
- **What:** for a pulsed output the grace before the controlled power cycle is
  `min(until − now, max_pulse)`, i.e. up to an hour. A `set_outputs` UV gets at most `max_uv_ttl`
  (120 s).
- **Scenario:** a long c5/c6 dose is running (`max_dose_s` defaults to 3600), the slot jams or
  faults, and the all-off / emergency off fails. `fault()` has dropped the leases, so "losing the
  lease switches it off" (SAFETY.md §2) no longer applies, and the power cycle of §6.5 waits for
  the pulse's own deadline.
- **Fix:** cap the grace by what the lease would have allowed:
  ```rust
  add((p.until - now).min(cfg.max_uv_ttl))      // or cfg.max_lease
  ```
  and add the case to `tests/unconfirmed_off.rs`.
- Not reproduced; found by reading.

---

## Part A: what now leaves the heater on, and what bounds it

| Failure | Heater behaviour | Bound |
|---|---|---|
| Reactor process dies or hangs | last duty | heater TTL: 30 s (adapters use min(`max_heat_ttl`, 30 s)) |
| Thermostat handler wedged | last duty | handler deadline 30 s → `Failed` → lease released |
| Thermostat run throws (e.g. all three thermometers fail) | last duty (a failed run has no effects) | 3 failed runs (60–90 s) → `Failed`; the device also faults after 5 failed operations |
| IR missing or implausible, rest of the reactor fine | `I + MPC`, `I` decaying | **none while pump1 doses** (A3); up to 25 min for `I` alone |
| IR plausible but wrong (stuck low) | up to full duty | none (as before the change; the old jump rule did not catch it either) |
| IR alternating around the cut-off | regulation continues | trip needs 3 consecutive good reads above the cut-off; one read at or below resets the count (before: one read tripped) |
| Script threads deadlocked (A1) | last duty | **none** except the over-temperature trip |
| Bus dead | last duty in the PCA9685 | TTL expiry, then failed off-writes → fault → all-off or power cycle (SAFETY.md §6.5, §6.7) |

Failed interlock IR reads no longer count towards the device's failure counter
(`chibio-hal-core/src/ops.rs` ~915), so a dead IR chip alone never faults the device.

---

## Part A: minor

1. **Snapshot is not atomic with a commit that emits.** `snapshot()` locks one script's timers at
   a time, while the commit holds all of them (`host.rs` ~705 against ~1088). A checkpoint can
   hold the emitter's new state without the subscriber's queued event (lost on resume), or the
   reverse (delivered although the emitter's state rolled back). Device-variable writes are
   applied before the state commit and read by the snapshot before the states, so vars and state
   can also be one run apart. Window: microseconds. Fix: lock all timers in `snapshot()`, as
   `shift_exp_time` does, and read `persisted_values()` inside.
2. **A run interrupted by a stop or shutdown consumes its one-shot or event.** `fire()` removes it
   when the handler starts; the forced checkpoint then has neither the timer nor the effects.
   SCRIPTING.md §3.6 says "A stop drops nothing". Either re-queue on an aborted run or fix the
   text. The same holds for a rate-limited checkpoint taken while a handler runs.
3. **Action tags restart at 1 in every reactor process**, and the HAL's ring still holds the old
   process's completions with the same tags (`runtime/mod.rs` `Actions::register`). Only timing
   (the first poll returns before the first action is registered) prevents a false `done`. Fix:
   start `next_tag` at a random 64-bit value.
4. **HAL restart:** every pending action is ended as `hal_restart`, including one issued on the
   new HAL instance before the poller noticed the restart (≤ about 3 s). Its real completion is
   then ignored.
5. **`wait_events` with `after_seq` above the HAL's last seq blocks for the full `max_wait`**
   (`ops.rs` ~534). Return at once instead; that also shortens item 4's window.
6. **A stopped run still issues its actions:** the commit skips the writes when the script is
   stopped but still commits state, publishes events and calls `start_actions` (`host.rs` ~1078,
   ~1125).
7. **`emit` checks only the emit count against the limit of 100**; `pump_run` / `pulse` check
   emits + actions (`engine.rs` ~779, ~870).
8. **A no-op handler run writes a full sample row.** The cycle's 5 s tick took the cycle from
   about 4 to about 15 sample rows per minute (light: 30 per minute). The CSV gets one row each,
   and the in-memory UI history (200 points, nearest-point downsampling) keeps few of the rows
   that carry `cycle.od`. Suggest no automatic sample for a run without writes or records.
9. **Chemostat with `chemostat_p1` above about 0.65:** pump1 doses continuously, but pump2 now
   runs 63 s per roughly 95 s cycle (deferred start + 20 s mixing), so inflow exceeds outflow.
   Legacy ran pump2 at 100 %. `a_cycle_waits_for_the_previous_pump_out` runs exactly this
   (p1 = 1.0) without checking the volume. Belongs to the open D2 (maximum for `chemostat_p1`);
   until then cap pump1 in the script or lower the option's `max`.
10. **`light` in a deferred cycle:** the LED goes off 60 s after `measured`, before the delayed
    next start (open D7).
11. **c2–c4 hold `uv.level` with no timeout** if `cycle` stops emitting (failed, or switched off
    under B1). Not new, but see B minor 6.
12. **Stale completion after a quick stop/start:** `hw.actions` survives a stop, so the
    `lease_lost` completion of an old action is delivered to the new run. Harmless for `cycle`.
13. **A failed measurement in `handle_settled` leaves earlier FP exports of that run applied**
    (the catch returns normally), so `cycle.fpN_*` can be from two different cycles.
14. **Interlock details:**
    - `high_reads` also counts while not heating and has no age, so one high read after heating
      starts can trip (conservative).
    - `overtemp_reads` has no upper hard limit; a large value disables the trip.
    - The internal-thermometer rule runs only on client `read_temperatures`.
15. **A stop that never succeeded reports its original reason.** `fault()` completes pending
    actions with the reason they were queued with, so a pump whose off-write kept failing is
    reported `completed` (`state.rs` ~436).
16. **Leftovers of the removed rules:**
    - "stale rule" wording in `ops.rs` ~298 and ~915, `chibio-hal-core/src/lib.rs` ~17 and
      SAFETY.md §2 "Backstop";
    - `latched: true` in `crates/chibio-web/tests/legacy.rs` ~144;
    - `SafetyConfigFile` has `deny_unknown_fields`, so a deployed `hal.toml` that still sets
      `ir_stale_after`, `latch_trips` etc. stops the HAL from starting (fails safe; note it for
      deployment).
17. **Lock inventory:** `EventHub.waiters` (taken under `L_state`) is missing from
    CONCURRENCY-REVIEW.md §2.1. No HAL lock-order violation was found.
18. **A pulse ending during a measurement that uses the same LED darkens the remaining shots**
    without an error (same class as TTL expiry before).
19. **Test gaps.**
    - Runtime: no test for the 1000-event queue overflow, events while paused, events to a failed
      script, HAL restart and `truncated` in the completion thread, tag reuse across processes,
      status against commit (A1), late ticks (A2).
    - HAL `completions.rs`: failed start or stop write, watchdog pause, re-init, Absent, lease
      lost during the start write, a pulse during `measure_spectrum`, UV pulse lease expiry and
      hazard grace (A4), concurrent pollers, shutdown waking a poller.
    - Interlock: failed reads not counting towards the fault counter, `high_reads` across heater
      off/on.

---

## Part B: SERIOUS

### B-S1. Changes of the active set must force a checkpoint

- **Problem:** checkpoints are rate-limited to 15 min; only start, stop, leave and shutdown are
  written immediately (STATE.md §5.3). B1 removes start and stop and says only that the active
  set "is part of the checkpoint". Implemented as written, a reactor process crash or power cut
  within 15 min of a switch resumes the old active set:
  - a controller the user switched off (or "All off" before opening the reactor) comes back on:
    heater, pumps, UV;
  - a cycle just switched on stays off;
  - a calibration that settled is lost.
- **Spec fix (B1.2, Persistence):** "`join` and every change of the active set (activate;
  deactivate by user, self, failure or experiment end; `deactivate_all`) write their event record
  and a checkpoint immediately and durably, as start and stop do today (STATE.md §5.3, D20)."
- This is within the sign-off: it carries the existing D20 rule over to the new operations.

### B-S2. Deactivation must work while paused or waiting

- **Problem:** B1.2 allows activation "only while joined and not paused" and says nothing for
  deactivation. If `deactivate_script` / `deactivate_all` are implemented with the same guard, the
  stop button fails during a HAL or device outage, and the controllers resume by themselves when
  it ends.
- **Spec fix (B1.2):** "`deactivate_script` and `deactivate_all` are accepted in every state of a
  joined reactor, including `Paused` and `WaitingForReactor {resume_pending}`. They change the
  active set (and the checkpoint, B-S1) even when nothing can be released at the HAL; a resume
  then starts only what is still active. Their reply means ownership is released; the outputs are
  off once the adapters have released the lease, at the latest at lease expiry (30 s)."
- Within the sign-off.

### B-S3. `od_calibration` cannot tell whether the thermostat is on

- **Problem:** step 1 waits for |`temp.ir` − `thermostat.target`| < tol "with no trend", and is
  "skipped if the thermostat is disabled". Under B1 the usual "off" is an *inactive* thermostat,
  and a script has no way to see another script's activity. With the thermostat attached but
  inactive, the calibration waits for the temperature forever (no timeout, by decision). If
  `thermostat` is not attached, reading `thermostat.target` cannot work at all.
- **Spec fix, two options:**
  1. Stays within the sign-off: an option `od_calibration.wait_temperature` (bool, default true),
     which the UI sets to false when the thermostat is not on; and state that `od_calibration`
     requires `thermostat` in the run.
  2. Small contract addition (needs the user's OK): a native `is_active("<script>")`, false for a
     script that is not attached, inactive or failed. This also serves B minor 6.
- Either way, define the temperature test with `read_temperatures()` rather than the sampled
  `temp.ir`, which keeps its last value on a failed read.

---

## Part B: answers to the review questions

- **Internally consistent?** Mostly. The inconsistencies are minor items 8, 11 and 13.
- **Fits the event design and the storage?** Yes, with B-S1 and minor items 1, 2, 9 and 10.
- **Fits the safety design and REFACTORING.md?** Yes once B-S1 and B-S2 are in. B4 relaxes G1 by
  decision; the reader must not be able to hold up writers (see B4 below).
- **Underspecified?** Yes: B-S1 to B-S3 and minor items 1–7.
- **B2 settling and `measure_od_raw`:** coherent in principle; the formulas and three details
  need writing down (below).
- **B4 WAL and locking:** readers never block the reactors, but a careless reader makes the WAL
  grow without limit; rules below.
- **Known point (emitted events are not in the record stream):** UI-BACKEND.md on `rust` already
  says so in B2 and records the result with `record()`. What remains is minor item 8.

### B2 in detail

- **Formulas are not given.** "Standard error of the EW mean", "EW slope" and "window" need
  definitions, or two implementers will write different tests. Note in the spec that an EW mean
  with factor α has an effective sample size of (2 − α)/α, so its standard error does not shrink
  with more readings. If the noise is above the tolerance the script never settles; without a
  timeout the `message` must say this.
- **Mean of raw against mean of OD.** `measure_od_raw(n)` returns the mean raw reading; today
  `measure_od` converts each reading and averages the ODs (legacy). The difference is of second
  order in the noise and negligible, but it is a deviation: list it as intended, and say where
  the `raw ≤ 0.001 → 0` rule goes.
- **The formula will live in three places:** the cycle (forward), `od_calibration` (inverse), and
  the manual "Measure OD now" (UI-REDESIGN G3, minor item 3). Keep `od.cal_a` / `od.cal_b` as the
  single source of the constants and test the two script functions against each other
  (round trip).
- **"Not accepted … `log_warn` → alert"** as written warns on every reading (every 15 s, without
  end). Say "once, when the condition starts".

### B4 in detail

- A WAL reader needs the `-shm` file: `chibio-web` needs write access to the experiment folder
  even with a read-only connection, and for an ended experiment (no `-wal` / `-shm`) it must be
  able to create them. Today everything runs as root, so this works; write it down.
- Readers do not block writers or the PASSIVE ticks. A read transaction left open (a cursor held
  while an HTTP response streams, a hung request) stops the WAL from being reset, and it grows
  until the disk is full. Rules for the spec:
  - materialise each chunk and end the transaction before the next;
  - never stream from an open cursor;
  - a time limit per statement;
  - the supervisor's tick alerts when the WAL exceeds a size.
- `end_experiment` and shutdown run `wal_checkpoint(TRUNCATE)`, which waits for readers
  (`busy_timeout` 5 s). Say that a busy result is tolerated and retried.
- The database lags the reactor by up to 60 s (flush interval). Charts must join the database
  range with the live `records` stream by `seq`; say so, or the newest minute is missing.
- Range queries: `records` has no index on `t_exp`. Either state that the reader finds the `seq`
  range by binary search on `(dev, seq)` (`t_exp` is monotonic within a segment), or add an index
  in the B7 migration.
- Say whether `from_t_exp` / `to_t_exp` mean corrected times, and what a point carries for
  tentative and unresolved segments (UI-REDESIGN D5 needs the flag).
- The shared read code should move out of `chibio-control` into a small crate, or `chibio-web`
  links the whole control runtime. The reader must check `user_version` and refuse a newer schema
  cleanly (B7 bumps it).
- The table at the top still lists B4 as a contract change "(RPC)"; after the decision there is
  no RPC.

---

## Part B: minor

1. **Activation check.** Not specified: whether its effects are discarded (it should be a
   read-only run in which state or variable writes, `emit`, `on(after)` and actions are errors),
   its deadline, and which thread runs it. The cycle's check reads `od_calibration.calibrated`,
   so `cycle` requires `od_calibration` in the run: say so; it affects `validate_config`,
   `chibioctl`, the soak and full-stack tools and the simulator tests, which set `od.zero` today.
2. **Deactivation details.** Say that queued named events are dropped at deactivation, and that
   completions of the script's timed actions still in flight are discarded. Otherwise a quick
   re-activation sees a stale `done` event, against "never sees stale events".
3. **Manual "Measure OD now" (G3, priority M)** after `od.zero` and `measure_od` are removed:
   which zero, and what is returned for a reactor that is not joined or not calibrated (raw
   only?). Not covered.
4. **Exports of an inactive script keep their last values** (`thermostat.duty`, `light.active`,
   `c5.uv_level`, `od_calibration.status` = `measuring` after a cancel). Say that the UI must
   read the active state, or that the runtime resets non-persistent exports.
5. **`ev.dt` / `ev.first` on re-activation.** Run history is persisted only with a pending timer
   (SCRIPTING.md §10), and deactivation drops the timers, so "`ev.first` only on the first
   activation" needs the history stored separately. Define `ev.dt` and `ev.missed` on
   re-activation.
6. **Dependent controllers.** With `cycle` off and `c2`–`c4` on, `uv.level` stays at its last
   value without end; `c1`, `c5`, `c6` and `light` just idle. Say whether these scripts get a
   time limit (as `light` has) or whether the UI warns.
7. **B5 `library()`.** The supervisor has no script engine and the declared ranges depend on the
   safety profile: make it per reactor. Dependent scripts (`c2` reads `cycle.*`) may not load on
   their own; the std test always loads them together with `cycle`.
8. **Calibration result row.** `record(#{zero, raw, true_od})` produces the keys
   `od_calibration.zero` etc.: the same name as the export, and the same source as the automatic
   samples written after every handler run. State how K2 / K5 find result rows (e.g. the rows
   that carry `od_calibration.true_od`, with `zero` and `true_od` not record-flagged).
   UI-REDESIGN E2 lists "calibrations" in the event log; with B6's event filter they will not
   appear, since they are samples.
9. **B6 runs in the reactor process.** A filtered backward scan for rare events over a long run
   is the kind of query B4 moved out. The existing index `records_event (dev, event)` covers
   `events=`; a `kinds` or `sources` filter has no index. Either serve old events through the B4
   reader too, or bound the scan.
10. **B7.** Say when a schema-1 database of an ended experiment is migrated (on the first
    `set_experiment_notes`?), and that readers (the B4 reader, external Python) must accept
    version 2.
11. **Stale wording.** B2 "survives restarts and stop/start"; B2 "no `enabled` option" for the
    cycle (it has none today; the thermostat's `enabled` now duplicates activation); the "Order"
    list numbering.
12. **Upgrade path.** A current experiment with `lifecycle: running/idle` checkpoints: map it
    (running → all scripts active) or require ending the experiment first.
13. **B3 `choices`.** `cycle.mode` accepts any string today (warning, treated as off). Say what a
    restored invalid value does (skipped, as other invalid restores) and that script writes to
    their own exports are validated as well.
14. **Sample volume.** "Samples after every handler run of an active script" together with 5 s
    and 2 s ticks gives 15–45 rows per minute per reactor (Part A minor 8). This sets the size of
    B4 queries and the CSV.
