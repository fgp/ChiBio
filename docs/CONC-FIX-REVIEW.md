# Review of the concurrency fixes (C1–C17)

Reviewed: `rust-wp-conc-coordinator` (219f224), `rust-wp-conc-runtime` (4d9d2b1),
`rust-wp-conc-hal` (ee2dbb7), `rust-wp-conc-supervisor` (b6b4550), each against
b743b99, and all four merged onto 7ac10f6 in a scratch worktree.

Method: read every diff and the new tests; test-merged the four branches onto
7ac10f6 (no textual conflict, the workspace builds); ran `cargo test
--workspace` on the merge (result in §5); wrote one probe test for the HAL
all-off/jam race and ran it on the merge and on 7ac10f6. Nothing was run on
the device. C2 and C6 were already fixed in b743b99 and are not covered.

## 1. Per finding

| # | Status | Where | New risk / gap | Test |
|---|---|---|---|---|
| C1 | Fixed | `control.rs` `status()` collects adapter, host and sink values before `status.read`; adapters report through the leaf lock `view` (`adapters/mod.rs`) | New edge `sampler → Store` (`update_age` and `read_temperatures` now write `temp.age` under the sampler lock, hooks included); no reverse edge found, but `sampler` is no longer a leaf as §2.2 says. `host.status()` still waits for `host.inner` during a `start` (compile), outside the status lock | Good. Gate on `acquire`, ordering-based, 20 s bound. Fails without the fix |
| C3 | Fixed | `stop_locked` → `cancel_resume` (`coordinator/mod.rs`): clears `resume_pending`, rewrites the checkpoint as idle | None found | Good. Covers Ready-later and restart |
| C4 | Mostly fixed | `server.rs` `Run::{Read,Mutate,Always,Safety}`; `device_op_until` skips a job past its deadline and stops waiting; safety lane on own threads | **Off-writes are now droppable** (M1). No per-lease sequence number, so interleaving B (stale "on" after a newer "off", both with fresh deadlines) is still open. A failed safety-thread spawn returns `Unavailable` instead of falling back to the pool. `wait_take_until` mixes `Instant` with `clock.now()` (virtual clock only) | Good. Executor-queue and pool-queue cases, safety lane with a one-thread pool. Sleeps of 30–400 ms, margins adequate |
| C5 | Fixed | `shift_exp_time` holds every `timers` lock across the shift; `after` stores `(d, mono)` and the due time is computed at commit | None. Lock order `inner < timers < base` holds | Good. Virtual clock, stress loop; can only pass falsely, not fail falsely |
| C7 | Fixed | `ScriptHost::stop` releases ownership under `inner` right after `request_stop` | None found | Good. Deterministic (auto-advance off) |
| C8 | Partly fixed | `note_epoch`: stale lower reports ignored; lease grants are "authoritative"; `force_reapply` clears `known_epoch` | A grant that carries the old epoch and is processed after another thread reported the new one counts as a HAL restart: 7 → 6 → 7, two extra re-applies (narrow window). `next_due` is not kept on re-apply, so each re-apply still doses. See §3 for 7ac10f6 | Sequential, one thread; tests the rule, not the race. Not brittle |
| C9 | Fixed | `pending_release` with at most 5 attempts, retried in `reconcile`, also released in `shutdown` | None. HAL side: `release` is on the safety lane, never dropped | Good |
| C10 | Fixed | `stops_slot_use` in `read_temperatures`, `stop_pumps`, spectrum restore (`ops.rs`) | None found | Good. Count-based |
| C11 | Fixed | record steps check `paused`; `unconfirmed_after_paused_write`; all-off returns `Unavailable` while paused | Behaviour change: `all_off` / `all_off_everywhere` now fail during a pause (only `chibioctl` calls them; HAL shutdown just logs it) | First test is weak: the assertion is skipped when the re-init already ran, and the unconfirmed mark is not checked. Second is good. 2 s slow write |
| C12 | Fixed | `restart_reactor` puts the process back and errors if it did not exit; refuses while the pid lock is held | None found | Covers only the lock-held path. The "did not die after SIGKILL" branch is untested |
| C13 | Fixed in the process, ineffective under the supervisor | `shutting_down` flag checked in `life_by` and `housekeeping`; `shutdown_run` waits 10 s for `life`; `main.rs` leaves on a second signal or after 25 s, releasing leases first | The bounds (10 s, 25 s) are longer than the supervisor's restart grace (8 s, `stop_grace`), so on a restart SIGKILL still comes first (M3) | Logic covered (`shutdown_run(100 ms)`, calls refused, checkpoint stays `running`). The `main.rs` path (second signal, 25 s) is untested |
| C14 | Fixed, approximately | `Served` computes `by = now + default deadline`; `life_by` refuses after it | `by` starts when the handler runs and uses the default, not the request's real deadline. **`stop` and `leave` are now dropped too** (M2) | `start_by` / `stop_by` only; 50 ms deadline, ordering-based. The `Served` mapping is untested |
| C15 | Fixed | `start` undoes a failed spawn: stop, release, join | Joins under `host.inner` (only on this error path) | Good. Injected failure for script and monitor thread |
| C16 | Mostly fixed | quarantine checked when a probe / all-off runs; all-off calls `on_jam`; `reinit_at` cancelled; `init_device` re-check; `shutting_down` set first; `ScanGuard` (B19) | **The quarantine check in `submit_all_off` returns `Ok(())` and drops the hazard** (M4). `boot_epoch` across HAL restarts is not solved here (7ac10f6 does it with `started_at`) | Three tests for the all-off items; fine. None for `reinit_at`, `init_device`, `ScanGuard`. The shutdown test depends on 150 ms inside a 400 ms window |
| C17 snapshot | Fixed | commit and `after` timers in one `timers` critical section; `snapshot` takes `timers` first | New edge `timers → ctx.state`, documented in the `host.rs` header; no reverse edge found | Good. Stress, consistent invariant |
| C17 stop vs start | Fixed | `ScriptHost.op` | `stop` holds `op` across the joins; only `start` / `stop` take it | 200 ms sleep; can only pass falsely |
| C17 `temp.age` | Fixed | writes under the sampler lock | See C1 | Stress; can only pass falsely |
| C17 history duplicate | Fixed | `history::push_replayed` | Dedup by segment, `t_exp` (1 ms) and values | Unit test, good |
| C17 `DataSink::flush` | Fixed | requeue on error, placeholder for `Invalid` | None found | Good |
| C17 current pointer | Fixed | `peek_current_experiment` in `join_current` | None | Good |
| C17 RPC client wait | Fixed | `timeout_at` on `Link.state`, bounded `drop_connection` | None | Good; 2 s bound for a 100 ms deadline |
| C17 `end_experiment` | Fixed | `ended` + pointer written under `current`; second `leave` to every reactor | The second leave has a 5 s deadline but the reactor honours 60 s (C14 `by`), so it can run after a following create + join; the reconcile poll repairs that | No test |
| C17 poisoned `exp_op` | Fixed | `exp_read` | None | Good |
| C17 rescan coalescing | Fixed | `Coalescer` | Errors are not shared: N queued callers each run a failing scan | Good; 400 ms sleeps, loose bound (1..=3) |
| C17 web | Fixed | 5 s acquire timeout; urgent lane (1 guard) for stop / release; `serialise()` around config edits | The urgent lane has one guard: while one `stop` is in flight (up to 60 s), a second stop or a `release_manual` fails after 5 s. Requests now fail with `unavailable` after 5 s where they used to wait | Good. `stop` test asserts < 800 ms against 1.5 s holders: fine locally, tight on a loaded machine |

## 2. Lock order

No violation found against CONCURRENCY-REVIEW §2 or the new `host.rs` header.
New edges, all one-directional:

- control: `adapters.st → view`, `sampler → Store` (+ hooks), `host.op → host.inner`,
  `host.inner → Store` in `stop` (already existed in `start`), `timers → ctx.state`.
- supervisor: `Coalescer.last` replaces `scan_op` at the same rank;
  `end_experiment` holds `current` across the two file writes.
- HAL: `unconfirmed_after_paused_write` reads the clock under `L_state` (allowed).

§2.2 of the review should be updated: `sampler` is no longer a leaf, and
`Slot.timers → ctx.state` is new.

## 3. Interactions

- **Merge**: the four branches merge onto 7ac10f6 without conflicts and build.
- **C8 × 7ac10f6**: compatible. After a HAL restart, `poll_device` calls
  `observe_boot_epoch(1)` (now ignored as stale) and then `force_reapply()`,
  which clears `known_epoch`; one re-apply. If `health()` fails on the poll that
  sees the drop, the re-apply waits for the poll where `health()` succeeds
  (`reapply_pending`); before C8 the epoch drop alone triggered it. The adapter
  is covered meanwhile by the lease grant (random lease ids).
  Residual double dose: if the adapter's re-acquire grant (epoch 1 against a
  known 6) is processed before maintenance calls `force_reapply`, there are two
  re-applies and two pump doses. This exists on 7ac10f6 already.
- **C9 × C4**: good. Retried releases go through the HAL safety lane.
- **C13 × supervisor**: M3.
- **C14 × supervisor's second leave**: see the table (low).
- **C14 × HAL branch**: `chibio_clock::request_deadline()` now exists; the RPC
  server could set it for `Run::Always` too, so `Served` reads the real deadline.

## 4. Must fix before merging

- **M1 (HAL, C4): off-writes can be dropped.** The adapter turns the heater off
  with `set_outputs(HEAT = 0)` and stops a pump with `run_pump(.., 0)`
  (`adapters/mod.rs`). Both are `Run::Mutate` and go through `device_op`, so
  one that waits more than 3 s behind a busy executor is now skipped and only
  retried 2 s later, with the same risk. Before, it ran when its turn came.
  Backstops are the heater TTL and the pump's own run time. Fix: treat a
  request that only lowers (all levels 0, duration 0) like `stop_pumps`
  (`device_op_safety`, `Run::Safety` or at least no skip).
- **M2 (coordinator, C14): `stop` and `leave` are dropped after their deadline.**
  A `stop` that waited 60 s for `life` now does nothing. Stopping is the safe
  direction; only `start`, `configure` and `join` need the check.
- **M3 (coordinator × supervisor, C13): align the grace times.** The reactor
  waits up to 10 s for `life` and up to 25 s overall, but `restart_reactor`
  kills after `stop_grace` = 8 s. Raise `stop_grace` (TIMING-REVIEW T32
  suggests 45 s) or shorten the reactor's bounds below it.
- **M4 (HAL, C16): admin all-off racing a jam leaves the heater on, and now
  reports success.** `all_off_device` drops the bookkeeping at submit time. If
  the job running ahead then jams the slot, `jam_slot` sees no outputs
  (`hot = false`), and the new check in `submit_all_off` returns `Ok(())`
  without using the captured `hazard`. Probe test (heater on, slow read in
  flight, `all_off` queued, then jam): no emergency off, no power cycle, heater
  still 0.3 after 6 s, `all_off` = `Ok(())`. Without the queued all-off the same
  jam is power-cycled. The hole exists on 7ac10f6 too (there `all_off` returns
  a `Bus` error); the fix made the report worse, not the hardware state. This
  violates SAFETY §6.7. Fix: in the quarantined branch, if `hazard` is set, run
  the emergency off / `mark_unconfirmed` path and return an error.

## 5. Test run on the merge (host)

`cargo test --workspace --no-fail-fast` on 7ac10f6 + the four branches: every
suite passed except one test.

- `chibio-hal-core --test leases_envelope stir_spinup_follows_legacy_sequence`
  failed in the workspace run and once in 6 repeats (`[1.0, 0.5]` instead of
  `[1.0, 0.5, 0.5]`: the last write was not yet logged), then passed 29 of 29
  on the merge and 29 of 29 on 7ac10f6. The test reads the call log right
  after `spinning_up` turns false, and `threads.rs` clears `spinup` under the
  lock before the safety pass writes, so this looks like a race in the test
  that predates the branches (the HAL diff does not touch that path). I did
  not see it fail on 7ac10f6, so a higher rate on the merge is not excluded.
- All new concurrency tests passed (control 159 passed, hal-core
  `concurrency_fixes` 10, rpc `transport` 20, supervisor 11 + `full_stack` 2,
  web `api` 13 / `legacy` 24).
- Probe for M4 (not committed anywhere): heater on with a 2 s TTL, slow
  `read_temperatures` in flight, `all_off` queued, then jam with a failing
  emergency off. Merge: `all_off = Ok(())`, calls `[ReadTemp, Probe, ...]`, no
  `EmergencyOff`, no power cycle in 6 s, heater 0.3. 7ac10f6: `all_off =
  Err(Bus)`, otherwise the same. Without the queued all-off both trees
  power-cycle.

## 6. Nice to have

- C8: key the epoch on the HAL's `started_at` and keep `next_due` across a
  re-apply, as the review recommended; this also removes the double dose.
- C4: per-lease sequence number for `set_outputs` / `run_pump`.
- C4: fall back to the blocking pool when the safety thread cannot be spawned.
- C16: an all-off that finds the slot quarantined should not return `Ok` even
  without a hazard (same principle as C11).
- Web: two urgent guards are not possible within the 32-request limit as it
  stands; consider not holding the urgent guard for the whole 60 s stop.
- Tests still missing: C11 unconfirmed mark, C12 undead process, C13 `main.rs`
  path, C14 through `Served`, C16 `reinit_at` / `init_device` / `ScanGuard`,
  `end_experiment` under `current`, the general HAL property test and the
  reactor stress test from review §6.
- Update CONCURRENCY-REVIEW §2.2 with the new lock edges.
