# Review of the timing fixes (TIMING-REVIEW §4 items 2, 3, 5, 6)

Base 6ef2190 (`rust`). Branches: `rust-wp-timing-hal` (a893cc2, items 3 and 6),
`rust-wp-timing-liveness` (ec94ea6, items 2 and 5). Read-only review; host
tests only, on a temporary merge of both branches (worktree removed again).

## Verdict

| Branch | Verdict |
|---|---|
| `rust-wp-timing-hal` | **Not mergeable as it is**: M1 (two existing chibio-control tests hang for ever). The HAL code itself is sound; no new hazard found. |
| `rust-wp-timing-liveness` | **Mergeable**; M2 should be fixed with it or right after (robustness, not safety). |

## Must-fix

**M1 (hal) — the confirmation sleep hangs two existing chibio-control tests.**
`do_scan` calls `self.clock.sleep(scan_confirm_delay)` on the caller's thread
(`scan.rs:179`). The chibio-control rigs build the HAL with
`HalCoreOptions::default()` on a `VirtualClock` and call `rig.hal.scan()`
directly from the test thread, which is the thread that advances virtual
time. After `sim.unplug` the Ready reactor is silent, the scan sleeps, and
nobody advances the clock. Seen with gdb (test thread in
`VirtualClock::wait_until` ← `Clock::sleep` ← `do_scan`):
- `coordinator::tests::concurrency::stop_cancels_a_pending_resume` (concurrency.rs:181)
- `coordinator::tests::lifecycle::faulted_device_pauses_and_resumes` (lifecycle.rs:137)

Both exist unchanged on the base, so the HAL branch alone breaks them; it is
not an effect of the merge. The rest of the control suite passes (162 passed,
with these two skipped). Fix: in the three control rigs
(`coordinator/tests/mod.rs:163`, `runtime/tests/e2e.rs:66`,
`runtime/tests/std_scripts.rs:461`) set `scan_confirm_probes: 0`, or run those
scans through `rig.drive(..)`. These files belong to chibio-control, so the
coordinator has to place the change. Production (SystemClock) is not affected.

**M2 (liveness) — the debounce is about 96 s, not about 6 s, against a HAL that hangs.**
`poll_device` calls `self.reactor.info()` with the `DEFAULT` RPC deadline,
which has been 30 s since 52576f3; nothing in chibio-control overrides it. A
poll that times out therefore takes 30 s, and three of them take
3 × (30 + 2) ≈ 96 s (base: one, ≈ 32 s). The comment on `HAL_POLL_FAILURES`
("every `poll_interval`, 2 s") and the "≈ 6 s" only hold for polls that fail
fast. Consequences:
- The run is shown as Running for ≈ 96 s with a hung HAL.
- Handler deadlines are suspended only once paused. A handler blocked on the
  hung HAL with a period below ≈ 96 s is still failed for good before the
  pause begins, so the second half of item 5 does not help in the K4 case it
  was written for.
- More failed runs count as strikes before the pause (base: at most one 30 s
  timeout before the pause; now up to three, e.g. a 31 s period reaches
  `max_failures` = 3 at ≈ 94 s). That is a small regression against the rule
  "a timeout may not put a component into a state that needs a person".
Outputs are not affected (HAL leases, TTL, interlock). Fix: poll `info()` with
a short deadline (2–5 s, `with_deadline`), or debounce on time since the first
failure (≥ 6 s) instead of on a count. The `hal_poll` tests use scripted
instant errors and cannot see this; add one with a slow `info()`.

## Per item

### 3 — stuck executor by heartbeat (T11, K2): correct
- `Beat<S>` forwards every `SlotBackend` method (all 11, including the
  default `emergency_off`); no backend override is lost.
- Lock order `state` → `heart` in both `run` and `status`; `Beat` takes
  `heart` alone. No inversion.
- *Heartbeat for ever without progress?* Only a job that loops over calls
  that return Ok/NoDevice/Bus without end. No such loop exists (retries are
  counted; C10 leaves loops on BusJam/Mux). Calls ending in BusJam, Mux or
  Timeout give no credit, so "keeps selecting a jammed slot" is still stuck.
- *Hung call inside a backend call:* caught: the beat is recorded only when
  the call returns, so `quiet_for` grows from the last beat (or job start).
- *What `stuck` protects now:* one call (or a stretch outside backend calls)
  silent for > 5 s, or > 5 s of calls that all end in jam/mux/timeout.
  *Lost:* the bound on the total length of one job. Front-of-queue safety
  passes of that slot now wait for the whole job; the bound is the job's
  structure only (spectrum: `steps` ≤ 255, ≈ 0.9 s per shot). Acceptable.
- Deviation from the review text: it wanted a kernel timeout (≈ 1 s) to count
  as progress. Here `Timeout` does not count. With C10 fixed a jam costs one
  failed call plus the emergency-off burst (≈ 2.5–3 s without a beat), below
  5 s, so K2's false positive is gone in practice.
- Tests: `t11_long_job…` and `executor::long_job_with_progress…` fail without
  the fix; `t11_single_hung_call…` and the jam unit test are guards (pass on
  old code too). Real-time margins 400–450 ms; stable in 3 runs and in 5 runs
  at 2× CPU oversubscription.

### 6 — scan confirmation (T16, K5): correct, apart from M1
- *Sleeping:* no lock and no bus held (state lock dropped; only the `st.scan`
  slot is held, so other scans coalesce or wait). The safety thread and the
  executors are not delayed. `auto_scan` and the re-init scan run on the
  maintenance thread, so `powercycle_tick` and bus recovery can be late by
  ≤ 0.6 s plus two probes. Supervisor scans sleep on an RPC thread.
- *Reactor really gone with the heater on:* during the confirmation the device
  stays Ready with all bookkeeping, so TTL, lease expiry, interlock and safety
  passes keep working (their failures feed the 5-failure fault path, which
  has its own off-or-escalate). Bookkeeping is dropped only afterwards, in the
  same critical section as `mark_unconfirmed` + all-off job. The hazard time
  is the remaining TTL from the absolute expiry, so the escalation deadline
  does not move; only the all-off attempt is ≤ 0.6 s (+ probe time) later.
  Still guaranteed (§6.7 holds; B1, B2 unchanged).
- *Jam path / B3:* only `SlotKind::Device` slots with a Ready device are
  suspects; Jammed slots and `keep_hot_unconfirmed` are untouched. A
  confirming probe that jams runs `on_jam` on the executor at once and
  replaces the result. `reprobe_slot` is immediate; `reset_fault` scans and
  the jam re-probe are not (harmless: they do not probe Ready devices).
- New, small: results of the other slots are now up to 0.6 s old when the
  routing table is written. A slot that jammed in that window is overwritten
  with `Device` and gets an `init` queued on a quarantined slot (old race,
  window widened from microseconds). See N1.
- Tests: `t16_one_failed_probe…` and `…silent_on_every_probe…` fail without
  the fix; `t16_reprobe_slot_stays_immediate` is a guard. Count-based, not
  brittle. `unconfirmed_off.rs` and `faults_scan.rs` pass with confirmation
  on (50 ms), which covers "gone with outputs on" through the new path.

### 2 — liveness on ping, SIGTERM before SIGKILL (T29, K1): correct
- `ping` decides; `status()` failures are logged only. Each child has its own
  thread, so a slow reactor delays only its own tick (now up to 20 s: ping
  10 s + status 10 s).
- *HAL grace of 30 s, new hazard?* No. A hung HAL was already alive for the
  6 failed polls (30–90 s) before any signal; the grace adds 30–35 s of the
  same state. What bounds outputs in that time is inside the HAL: leases
  (30 s, reactors cannot renew through a dead RPC side), heater/UV TTL, pump
  cap, interlock; and the watchdog gate (a blocked state lock or a stuck
  executor stops the kicks). On SIGTERM the HAL stops serving, sets
  `shutting_down`, runs all-off, then stops the watchdog; if that blocks, the
  gate or the SIGKILL ends it. The only cost is a truly hung HAL being
  replaced ≈ 30 s later.
- *`term_sent` resets:* on spawn and on a successful poll, for both. Two
  gaps, both minor: N2 and N3.
- Tests: `a_failing_status…` and `an_unresponsive_reactor…` fail on the old
  code; `escalation…` is a pure function test. The SIGTERM test needs
  `/bin/bash`, waits up to 10 s per step and passed under load. No test for
  the HAL path (same helper), none for a *blocking* `status()`.

### 5 — pause debounce and deadline suspension (T25, K4): see M2
- *Meanwhile:* handlers keep starting and adapters keep renewing; outputs are
  bounded by the HAL as before. Safe; the cost is M2.
- *HAL-restart re-apply:* intact. `started_at` is compared on every
  successful poll, so a restart inside the debounce window (no pause) still
  sets `reapply_pending` and re-applies once; `set_safety` follows `changed`.
  Tested for 1 and 3 failures.
- *Lock order:* `pause`: `paused_at` only. `resume`: `paused_at` (released) →
  `inner` → each `ctx.run` → atomics → wake/monitor signal. `start` takes
  `paused_at` alone (under `op`). Nothing takes `inner` or `paused_at` while holding
  `run`; `phase` is still taken alone. Deadlines are shifted before `paused`
  is cleared, and the monitor reads `paused` under `run`, so it cannot see an
  unshifted deadline. The monitor is woken on resume (needed: it sleeps
  without a deadline while paused).
- *`sleep` loop:* no busy-spin. An iteration without waiting happens only
  when `paused` flips between the filter and `check_deadline`; the next
  iteration waits for `end`.
- *STALL:* a paused script thread waits in `Waiting(None)` (no STALL); a
  handler is in `Phase::Handler` (no STALL, deadline suspended). So a paused,
  blocked script is not failed as stalled. It does not escape for ever: on
  resume the deadline runs again with the time that was left. While a pause
  lasts, a wedged handler is not detected; acceptable, since nothing is
  controlled during a pause and `stop` still works.
- Tests: `handler_deadlines_are_suspended_while_paused` (virtual time, fails
  on old code) is good. Missing: `sleep` whose end falls inside the pause,
  and M2.

### Merge
Textually clean (no file in common). No semantic interaction between the two
branches. The one cross-crate effect is M1 (hal branch vs existing control
tests).

### Test runs (host, merge of both)
- New tests 3×: all pass (timing_hal 5, executor 2, hal_poll 4 + deadline 1,
  supervisor 3). Real-time ones 5× more at 2× CPU oversubscription: pass.
- Full suites: chibio-hal-core, chibio-hal, chibio-sim, chibio-supervisor
  pass. chibio-control: 162 pass, the two tests of M1 hang.

## Nice to have
- N1 (hal) Before writing the routing table, drop results of slots that
  became Jammed since they were probed.
- N2 (liveness) Do not clear `term_sent` on a later successful poll: a child
  that answers again but hangs in its shutdown restarts the whole count. Both
  children stop serving first today, so it does not bite.
- N3 (liveness) `restart_reactor` (supervisor.rs:1172) does not reset
  `term_sent`; a replacement that never answers could get SIGKILL without
  SIGTERM.
- N4 (hal) `gate()` still prints `busy_for` in "stuck … for N s"; print the
  quiet time. Stale docs in the shared contract: `chibio-api/src/hal.rs:407`
  and `backend.rs:44` still define `stuck` by `busy_for` (contract change:
  needs the coordinator).
- N5 (hal) The confirmation sleep ignores the stop signal (≤ 0.3 s at
  shutdown); document that `Timeout` gives no heartbeat credit, against the
  review text.
- N6 (liveness) `last_status` goes stale without a mark when `status()`
  fails; a HAL TERM→KILL test; a test with a blocking `status()`.
