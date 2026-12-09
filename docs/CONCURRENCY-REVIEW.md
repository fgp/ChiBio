# Chi.Bio OS (Rust stack) — concurrency review

Reviewed 2026-12-09 on branch `claude/chi-bio-rust-rewrite-1689bc`. The tree
changed during the review: commit 2cbdc80 ("HAL: never drop hazardous output
bookkeeping without a confirmed off; script runtime lock order") landed
half-way, and `chibio-supervisor/src/supervisor.rs`, `chibio-rpc` (new
`pidlock.rs`), `chibio-control/src/main.rs` and `storage/packets.rs` had
uncommitted edits when this was written.

**How this was done, and its limits.**

- Four sub-reviews read the HAL, control runtime/store/adapters, control
  coordinator/storage, and rpc/supervisor/web sources in full. I read
  `chibio-clock` myself.
- I re-read the cited lines of the findings marked **V** below and agree with
  them. Findings marked **1** rest on one reading.
- Everything is static tracing. No finding was reproduced in a test and no
  stress test was written. `cargo test -p chibio-hal-core -p chibio-hal -p
  chibio-rpc` passed once without hangs (before 2cbdc80).
- Line numbers:
  - HAL: findings C2 and C11 were re-checked against 2cbdc80 and carry its
    line numbers. The other HAL line numbers (§2.1, §4, C10, C16) predate that
    commit and may be off by up to ~30 lines.
  - Supervisor: line numbers predate the uncommitted edits there.
  - Everything else: working tree at review time.
- `docs/REVIEW.md` items (B1–B19, D3, D6) are not repeated; they are cited
  where a finding interacts with them.

---

## 1. Verdict per process

| Process | Deadlock (lock cycle) | Lost wake-up | Blocking while holding | Unsafe interleavings |
|---|---|---|---|---|
| `chibio-hal` (hal-core, bus, server) | None; total order proven (§4.1) | None (§4.2) | None on core locks; the bus lock is held for one burst by design | **Yes**: C2, C10, C11; smaller ones in C16 |
| `chibio-reactor` (control) | None after the B4 fix (§4.3) | None (§4.4) | **Yes**: C1 (status lock → adapter lock → HAL RPC) | **Yes**: C3, C5, C6, C7, C8, C9, C13, C14 |
| `chibio-supervisor` | None (§4.5) | n/a (polling threads) | Bounded only (RPC/terminate under per-child `op` locks) | C12; smaller ones in C17 |
| `chibio-web` | None | n/a | No std guard across `.await` | Unbounded semaphore waits (C17) |
| `chibio-rpc` (in every process) | None | None | Bridge is sound (§4.6) | **Yes**: C4 (requests executed after the client gave up) |
| `chibio-clock` | None (§4.7) | None | None | None; one usage rule to keep (§4.7) |

In short: I found no lock-order cycle and no lost wake-up anywhere in the
current tree. The B4 deadlock is fixed (2cbdc80). What remains are one
blocking chain that takes the reactor's status RPC down exactly when the HAL
is slow (C1), one way to lose a pending power cycle in the HAL (C2), and a
set of ordering problems around stop, resume, timeouts and re-apply.

---

## 2. Lock inventory and order graphs

`A → B` means B is acquired while A is held. "Leaf" means nothing else is
taken under it.

### 2.1 HAL process

Threads: `hal-watchdog`, `hal-exec-<slot>` ×N, `hal-safety`, `hal-maint`
(all clock participants, started under a `Hold`), main (signal poll), RPC
blocking-pool threads (one per request).

| Lock | Where | Protects | Held across |
|---|---|---|---|
| `L_state` = `Inner.state` | `hal-core/src/lib.rs` (`Inner::lock`) | devices, slots, leases, scan slot, pause and power-cycle flags, `shutting_down` | `Exec.push` (`L_exec`, then `Signal::raise`), `L_wd`, `clock.now()`, tracing. Never a backend call, a clock wait or a one-shot wait |
| `L_wd` = `Inner.watchdog` | `lib.rs` | `WatchdogStatus` | `L_exec` once (`health()`, guard is a tail-expression temporary) |
| `L_exec[slot]` = `Exec.state` | `executor.rs:39` | queue, `current`, `stopped` | `clock.now()` only; jobs are dropped outside it |
| `OneShot.val` + `Signal` | `oneshot.rs` | reply value | nothing |
| `Bus.inner` + condvar `ready` | `chibio-hal/src/bus.rs:180` | I2C fd, `recovering` | one whole burst including kernel I2C timeouts; never a sleep (asserted, `gpio.rs:93`) |
| `Bus.reset_pin`, `Bus.track`, `RealBackend.watchdog` | `bus.rs`, `backend.rs:48` | mux reset pin, stats, watchdog pin | leaf (reset pin: the 100 ms reset pulse) |
| sim `world` | `chibio-sim/src/sim.rs:361` | simulated world | physics, `clock.now()`; hang/latency waits happen without it |
| atomics `HalCore.shut`, `SIGNALS` | `lib.rs`, `main.rs:65` | single-entry shutdown, signal count | — |

Order: `L_state < L_wd < L_exec < Signal.state`, and `L_state, L_exec <
clock.state < Signal.state` (the clock registers its waker under its own lock;
`raise` calls wakers after releasing the signal lock). Bus and sim locks are
never nested with a core lock. **No cycle.**

### 2.2 Reactor (control) process

Threads: `script:<name>` ×N, `script-monitor`, `adapters`, `coordinator`
(maintenance) — all clock participants; main; RPC blocking-pool threads;
`api-hal` (one per lifecycle/measure call, `coordinator/served.rs`).

| Lock | Where | Protects | Held across |
|---|---|---|---|
| `Inner.life` (Mutex) | `coordinator/mod.rs:263` | lifecycle, `Run`, checkpoint writer | file reads, Rhai compile, `host.stop()` (joins script threads), all flush/checkpoint fsyncs, and every lock below. Maintenance only `try_lock`s it |
| `Inner.status` (RwLock) | `coordinator/mod.rs:264` | reported status, `hal_ok`, `info`, `run_state` | **read guard in `control.rs:46-72` spans `adapters.st`, `host.inner`, sink locks** (C1) |
| `ScriptHost.inner` | `runtime/host.rs:132` | loaded scripts, slots, thread handles | `start`: Rhai top-level eval, store, thread spawn, `reg_rx.recv`; `status`/`snapshot`: slot locks. Released before joins in `stop` |
| `Slot.status` | `host.rs:101` | script state, failures | `Slot.timers` (in `status()` only) |
| `Slot.timers` | `host.rs:100` | timers | `Timeline.base` |
| `Timeline.base` | `runtime/mod.rs:177` | (mono, t_exp) origin | `clock.now()` |
| `ctx.state`, `ctx.run`, `ctx.decl`, `ctx.fns`, `ctx.compute_since` | `runtime/engine.rs:100-116` | script state, deadline, declarations | `ctx.state` → `sink.fast` once at start; `ctx.run` → clock |
| `RawAdapters.st` | `adapters/mod.rs:309` | leases, applied outputs, pump state, errors | **every HAL RPC of a step** (`mod.rs:610` to end of `step`), store reads/writes and their hooks |
| `RawAdapters.sampler`, `.known_epoch`, `HealthRegistry.*` | `adapters/mod.rs` | sampling times, last boot epoch, health set | leaf |
| `Store.inner` (RwLock), `Store.hooks` | `store/mod.rs:108-109` | variables, hook list | `clock.wall()`; hooks are called after both are released |
| `DataSink.writer` | `coordinator/sink.rs:103` | `RecordWriter` | packet write + fsync; `fast` briefly |
| `DataSink.fast` | `sink.rs:102` | stream/time context, pending records, history | clock reads; never I/O |
| `DataSink.alerts`, `.last_flush`, `Inner.trust`, `names_at`, `Coordinator.threads`, ownership-hook `prev` | — | — | leaf |
| atomics: `ctx.stop`, `deadline_hit`, `Env.paused`, `Monitor.stop`, `reapply`, `sink.dirty/flushed`, `trusted` | — | flags | flag always set before the matching `Signal::raise` |

Order:

```
life < status(RwLock) < { host.inner, adapters.st }
host.inner  < Slot.status < Slot.timers < Timeline.base < clock
host.inner  < ctx.state < sink.fast
adapters.st < { Store.inner, Store.hooks, known_epoch, health } ; adapters.st → HAL RPC
life < sink.writer < sink.fast < { last_flush, clock }
```

**No cycle.** Script, monitor and adapter threads never take `life` or
`status`; hooks never take them either (`coordinator/mod.rs:472`,
`adapters/mod.rs:325` checked).

### 2.3 Supervisor

Threads: `sup-hal`, `sup-scan`, `sup-time`, `sup-r-<device>` per reactor,
scoped fan-out threads, main, RPC blocking pool.

| Lock | Protects | Held across |
|---|---|---|
| `scan_op` | one scan at a time | `hal.scan()` RPC (35 s), `ensure_reactors` |
| `exp_op` (RwLock) | create/end vs reconcile | store I/O, join/leave RPCs (60 s) |
| `reactors` | device → child map | `r.inner` (filter closure) |
| `current` | cached experiment, experiment.json writes | file RMW with fsync; `trust` |
| `hal_op` | HAL process operations | `hal_child`, spawn, `health` RPC; at shutdown `terminate` (30 s + 5 s) |
| `r.op` (per reactor) | reactor process operations | `r.inner`, `hal_child`, ping, `force_release` RPC, spawn, terminate (8 s + 5 s) |
| `r.inner`, `hal_child`, `trust`, `hal_devices`, `NtpProbe.cache` | process state, clock trust | `trust`: `clock_settime` + one fsync; `NtpProbe.cache`: `timedatectl` without timeout (only `sup-time`) |

Order: `scan_op < exp_op < { reactors, current } < r.op < { r.inner,
hal_child, trust, hal_devices }`; `hal_op < hal_child`. **No cycle.**

### 2.4 Web, RPC client, clock

- Web: `Backend.reactors`, `Backend.entries`, `LegacyState.ui` (std mutexes,
  synchronous closures only); `sup_sem` and per-reactor `sem` (tokio
  semaphores, 10 permits, never nested).
- RPC client: `Link.state` (tokio Mutex, held across connect ≤ 1 s), `closed`
  atomic, a `sync_channel(1)` per facade call. Server: `watch` stop + `mpsc`
  done.
- Clock: `VcInner.state` (+ `cv_wake`, `cv_quiet`), `SignalInner.state`
  (+ `cv`). Order `clock.state < Signal.state`.

---

## 3. Findings

Severity is the consequence for the hardware and the run. **V** = I re-read
every cited line; **1** = one reading (sub-review). "Confirmed" = every step
traced in the code; "suspected" = at least one step inferred.

### C1 — Medium-High — `status()` blocks behind the adapter thread's HAL calls and freezes the status lock (V, confirmed; the kill cascade is suspected)

- `coordinator/control.rs:46`: `let st = i.status.read()` is held for the
  whole function.
- `control.rs:54-56`: `i.adapters.status()` → `adapters/mod.rs:365`
  `self.lock_st()`.
- `adapters/mod.rs:610`: the adapter thread takes `st` and keeps it through
  `reconcile`/`renew`/`apply_outputs`/`apply_pumps`, i.e. across
  `reactor.release/acquire/renew/set_outputs/run_pump` (up to four passes, each
  RPC up to ≈ 3.25 s).

Interleaving:

1. Adapter thread holds `adapters.st` inside a slow HAL RPC (queued behind a
   spectrum job, D6) or a hung one.
2. An RPC thread runs `status()`: takes `status.read`, blocks on `adapters.st`.
3. Maintenance (`poll_device`, `set_run_state`) calls `status.write()` and
   blocks behind that reader. std's futex RwLock prefers writers, so every new
   reader (`device_ready()`, `run_state()`, further `status()` and `records()`
   calls) now blocks too.
4. A `stop` holding `life` blocks at `set_run_state(Stopping)` before
   `host.stop()` is called.

Consequences:

- The status RPC (2 s deadline) fails while the HAL is slow. The supervisor
  uses it as its liveness poll (`supervisor.rs:627-652`) and SIGKILLs the
  reactor after `max_poll_failures` in a row. Whether six in a row are reached
  depends on how much of each 5 s the adapter holds `st`; with a hung HAL
  that is most of the time.
- Maintenance stalls: no pause transition, no flush, no checkpoint.
- A script's `read_temperatures()` (`adapters/mod.rs:447-450`) also waits for
  `st`; the wait counts against its handler deadline.
- Not a deadlock: the adapter thread needs neither `status` nor `life`.

Fix: in `status()`, collect `adapters.status()`, `host.status()` and the sink
values before taking `status.read` (or clone the cell and drop the guard).
Keep `errors` and the lease count in a small mutex that is never held across
a HAL call. Rule: `Inner.status` is a leaf.

### C2 — Medium-High — HAL: a probe that identifies a hot-jammed slot erases "hot"; the pending power cycle is dropped (V, confirmed, still present in 2cbdc80)

2cbdc80 added `keep_hot_unconfirmed` for `Probe::Empty` and
`Probe::Unidentified` (`scan.rs:166, 172`). The `Probe::Id` path does not
call it:

- `scan.rs:284`: `st.slots.insert(s, SlotKind::Device(id.clone()));`
  replaces `Jammed { hot: true }`.
- `scan.rs:298`: `d.reset_outputs().hazard(..)` is `None`, because
  `jam_slot` already cleared the device's outputs (`state.rs:537-541`,
  `.handled()`), so nothing is marked `unconfirmed_off`.
- `lib.rs:459-466`: after a failed emergency off, `on_jam` only sets
  `powercycle_at`. It relies on `Jammed { hot: true }` surviving.
- `threads.rs:230-240`: `powercycle_tick` looks for `Jammed { hot: true }` or
  `unconfirmed_off`, finds neither, and logs "no longer needed".

Two ways to get there:

- Without a race: slot jams with HEAT on, emergency off fails, power cycle
  scheduled after the grace time. The back-off re-probe (or an operator
  reset) reads the ID chip successfully. The slot becomes `Device`, `init` is
  queued, and `init` jams again. `jam_slot` now sees previous kind `Device`
  with empty outputs: `hot = false`, attempts reset to 0. The power cycle is
  cancelled with the heater physically on.
- As a race: a scan has already collected `Probe::Id` for the slot; a later
  job on the same executor jams with HEAT on before the scan's routing update
  (`scan.rs:145-150`). Same result.

Fix: call `st.keep_hot_unconfirmed(s, now)` before `scan.rs:284` (a
successful `init` calls `confirm_off`, which clears it), and in the `Err`
branch of `on_jam` call `mark_unconfirmed(slot, ..)` so the power cycle does
not depend on the slot kind. Confidence high in the logic; the trigger needs
a jam that the ID read does not provoke but the PWM write does.

### C3 — Medium — `stop` while a resume is pending does nothing; the run starts later (V, confirmed)

- `coordinator/mod.rs:1511`: `if !life.active { return; }`.
- After joining a checkpoint with lifecycle `running` on a device that is not
  Ready, the state is `WaitingForReactor { resume_pending: true }` with
  `life.active == false` (`mod.rs:845-854`).

Sequence: process restarts, HAL down or device faulted → user presses stop →
`Ok(())`, nothing changes → device becomes Ready → housekeeping
(`mod.rs:703-706`) runs `do_resume` → scripts and heater start.

Fix: in `stop_locked`, when `resume_pending` is set, clear it, set Idle and
persist a checkpoint with lifecycle Idle.

### C4 — Medium — a mutating HAL request can run after its client saw `Timeout`; the adapter re-sends pumps (V for the mechanism, confirmed; frequency low)

- `chibio-rpc/src/server.rs:61`: the deadline is checked before starting only
  for `abandonable` handlers. `set_outputs`, `run_pump`, `acquire`, `renew`,
  `release`, `all_off` are not (`server.rs:116-177`).
- In the HAL the job then waits in an unbounded executor queue with no
  deadline (`oneshot.rs:35-42` loops for ever).
- Client side: `Timeout` is `Ambiguous` (`adapters/mod.rs:261`); the pump
  state is reset (`rate = NaN`, `mod.rs:925-930`) and the next pass calls
  `run_pump` again (`mod.rs:904`). HAL `run_pump` sets `until = now +
  duration` when it executes.

Interleaving A: the slot executor is busy for 2.9 s. `run_pump#1` executes at
2.9 s, its reply misses the 3 s deadline. The adapter re-sends; `#2` executes
at time `b`. The pump runs `(b − 2.9 s) + run` instead of `run`.

Interleaving B (rare): the HAL process stalls for a few seconds. Buffered
requests are read in a burst with fresh relative deadlines (tarpc sends
time-remaining at encode time) and each goes to its own blocking thread, so a
stale `set_outputs(on)` can be enqueued after a newer `off`.

Related, suspected: each timed-out call leaves one blocking-pool thread
parked in `wait_take`. With a stuck executor and the adapter retrying, the
pool (default 512, never configured) fills in minutes; after that `all_off`,
`all_off_everywhere` and `force_release` for other slots never start. The
supervisor kills the HAL after six failed `health` polls, so this heals
itself, but targeted all-off is unavailable meanwhile.

Fix: pass the request deadline into `device_op` and have the executor skip a
job whose deadline has passed before it starts (not starting is always safe;
the client already treats the result as ambiguous). Add a per-lease sequence
number to `set_outputs`/`run_pump` so stale ones are rejected. Give `health`
and the admin all-off calls their own small pool.

### C5 — Medium — `shift_exp_time` is not atomic against timer evaluation (V, confirmed)

- `runtime/host.rs:469-476`: `timeline.shift(g)`, then for each slot
  `lock(&s.timers).shift(g)`.
- `host.rs:670-675`: a script thread locks `timers`, reads
  `env.timeline.exp_now()`, fires what is due.

`g` is the clock-confirmation gap, typically the downtime before a resume
with an unconfirmed clock, so it can be hours.

Interleaving: maintenance shifts the timeline. A script thread, woken by a
due timer, locks its `timers` before maintenance reaches that slot. It sees
`now = N + g` with unshifted timers, fires early with `missed ≈ g/period` and
sets `next_due ≈ N + g + p`. Maintenance then adds `g` again: `next_due ≈ N +
2g + p`. That handler does not run for about `g` seconds while the script
counts as healthy, so the adapters keep renewing lease and heater TTL at the
last duty (D3).

More likely variant: a handler that runs during the shift and calls
`on(after(d), ..)` computed its due time before the shift; it is added
unshifted (`host.rs:731-734`) and fires about `g` early.

Fix: in `shift_exp_time`, lock every slot's `timers` first, then shift the
timeline and the timers, then unlock (keeps `timers → base`). Store `d`, not
the absolute due time, for pending `after` timers.

### C6 — Medium — `hal_ok` becomes true although `health()` failed (V, confirmed logic; consequences partly suspected)

- `coordinator/mod.rs:585-592`: on reconnect, safety config and
  `hal_restarted` are set only `if let Ok(h) = self.hal.health()`.
- `mod.rs:636-638`: `st.hal_ok = true` unconditionally, so `health()` is not
  retried. Start-up has the same shape (`mod.rs:289-292, 337`, fallback
  `SafetyConfig::test()`).

Effects: (a) if `health()` times out at start-up while `info()` succeeds, the
store keeps the test cap (35 °C setpoint) for the life of the process; a
37 °C setpoint is clamped silently. (b) on reconnect, no `force_reapply()`.
The adapters still recover on their own because lease ids are random per HAL
start (`LeaseExpired` → re-acquire → re-apply).

Fix: leave `hal_ok` false until `health()` has succeeded.

### C7 — Low-Medium — `ScriptHost::stop` releases ownership only after all joins (V, confirmed)

`host.rs:409-421`: `request_stop` for all → join all → `release_all`. One
script inside `measure_od(16)` (≈ 16 s) or a slow HAL call (≤ 10 s) keeps
every other script's outputs, including the heater, at their last values for
that long; those scripts are still healthy, so the TTL is renewed.

Fix: call `release_all` for every slot right after `request_stop`, before
joining. Late writes are already rejected by the ownership check.

### C8 — Low-Medium — out-of-order boot-epoch reports cause repeated re-applies and extra pump doses (1, confirmed)

`adapters/mod.rs:393-412`: any difference counts as a change. Three threads
report epochs (adapter, script spectrum observer, maintenance). On a bump
5 → 6: A reports 6 (re-apply), B reports a stale 5 (re-apply), next report of
6 (re-apply). Each clears `st.pumps` (`mod.rs:614-615`), so `apply_pumps`
issues a fresh `run_pump` immediately: up to two extra doses.

Fix: accept only increases within one HAL instance (key on `started_at`); on
re-apply keep each pump's `next_due`.

### C9 — Low-Medium — a failed lease release is forgotten (1, confirmed)

`adapters/mod.rs:673-682, 947`: the lease record is removed before
`reactor.release`; on timeout it is only noted. If the HAL never processed
it, the outputs of a stopped script stay on until lease expiry (≤ 30 s) or
the heater TTL, and nobody sends a zero.

Fix: keep a "to release" list and retry, or write zeros on the old lease
first.

### C10 — Low-Medium — HAL jobs keep selecting a slot after it jammed (1, confirmed)

- `ops.rs` `measure_spectrum` restore loop: `sb.set_output` for every touched
  output even after `Err(BusJam)`.
- `stop_pumps` continues over all leased pumps after an error.
- `read_temperatures` does three reads before checking for a jam.

Each extra select holds the shared bus lock for one kernel I2C timeout plus a
mux reset (≥ 200 ms). This stalls every other reactor's executor (their
safety passes and pump stops) and delays `on_jam` for the hot slot. With
enough outputs the job can exceed the 5 s stuck threshold, which power-cycles
all reactors because of one bad slot.

Fix: break out of these loops on `BusJam | Mux` and mark the rest dirty.

### C11 — Low-Medium — HAL pause: record steps ignore `paused`; admin all-off reports success without writing (V for the line sites, confirmed; extends B12)

- `ops.rs:281, 357`: the record step of `set_outputs`/`run_pump` checks
  `is_ready()` and the lease, not `st.paused`. A write in flight when the
  watchdog gate fails is recorded as on after `pause()` reset the bookkeeping.
- `ops.rs:778, 810`: `all_off_device` and `all_off_everywhere` queue nothing
  while paused and return `Ok(())`. After a stop shorter than the hardware
  watchdog trip (B12) the outputs are physically on and an operator "all off"
  reports success.

Fix: check `st.paused` in the record steps; while paused still attempt the
off (ignoring errors) or return `Unavailable`.

### C12 — Low-Medium — `restart_reactor` spawns a second process when the old one did not die (1, confirmed; file has uncommitted edits)

`supervisor.rs:1033-1039`: `proc.take()`, `terminate(8 s)`; a failed kill
("did not die after SIGKILL", `children.rs:143-147`) is only logged, then
`spawn_reactor` force-releases the live process's leases and starts a second
`chibio-reactor` for the same device. A process stuck in an uninterruptible
fsync does this. `reactor_tick` handles the same case correctly (keeps `proc`
until `try_exited`). Fix: put the process back and return an error.

### C13 — Low-Medium — reactor shutdown has no bound, and requests can still run after the final checkpoint (1, confirmed)

- `main.rs:128-129` → `shutdown_run` takes `life` blocking
  (`coordinator/mod.rs:1532`). It can wait behind a `join` (`read_all`, B7), a
  `start` (compile) or a `stop` joining a script inside a HAL call.
- A second SIGTERM/SIGINT is swallowed (tokio's handler stays installed); only
  the supervisor's SIGKILL ends a hang.
- `server.shutdown()` does not wait for started blocking closures
  (`server.rs:314-316`). A queued `stop` that runs after `shutdown_run`
  overwrites the "running" checkpoint with Idle; a queued `start` starts
  scripts after the final checkpoint.

The ordering itself is right: `host.stop()` releases ownership, the adapter
thread (still running) turns the outputs off, then checkpoint and flush, then
the adapters release their leases.

Fix: a `shutting_down` flag checked under `life` by start/stop/join/leave; a
watchdog that exits after N seconds, or exit on the second signal.

### C14 — Low-Medium — lifecycle RPCs that time out while queued on `life` still execute later (1, confirmed)

`served.rs:27-44` + `server.rs:60`: the handler future is dropped at the
deadline (start 15 s, stop 60 s), but the pool thread and its `api-hal`
thread stay queued on `life`. Example: `stop` is slow, the user's `start`
times out at 15 s, and the run starts anyway when the stop finishes. Fix:
check the request deadline after acquiring `life`.

### C15 — Low — thread-spawn failure in `ScriptHost::start` leaves orphan script threads (1, confirmed by two readers)

`host.rs:361-376`: `?` returns with earlier script threads running, ownership
claimed, `running == false`. `stop()` then returns early (`host.rs:399`) and
nothing can stop or join them. Fix: on error, stop and join the created slots
and release ownership.

### C16 — Low — further HAL items (1)

- Quarantine is checked when a job is submitted, not when it runs: a probe or
  all-off queued behind the job that jams the slot selects it once more. An
  all-off job that is first to see the jam does not call `on_jam`.
- `reinit_at` is not cancelled when the watchdog stops again
  (`threads.rs:147-176`): the forced re-initialisation scan probes unpowered
  reactors and produces spurious Absent / Jammed states.
- `init_device` sets `Ready` without re-checking `d.slot`/`init_pending`
  after the unlocked `sb.init()`; a renew-triggered init racing a duplicate-id
  scan leaves an inconsistent state until the next scan. No hardware effect.
- `shutting_down` is set after the all-off (`lib.rs:711`). A blocking closure
  that outlives `server.shutdown()` can acquire and switch an output in
  between. Suspected; set the flag first.
- `boot_epoch` restarts at 1 with every HAL process, so it does not identify
  a HAL restart on its own. The adapters are saved by random lease ids.
- B19 is still open: `st.scan` is not cleared by a guard.

### C17 — Low — further items in control, supervisor, rpc, web (1)

- `snapshot()` is not atomic with a handler's commit and its `after` timers
  (`host.rs:537-551` vs `721-735`): a checkpoint in between loses a pending
  one-shot.
- `ScriptHost::stop` racing `start` at host level would release the new run's
  ownership (owner key is the script name). Not reachable today (the
  coordinator serialises on `life`).
- `temp.age` can read stale-high for up to ≈ 10 s (`adapters/mod.rs:482-491`
  vs `434-445`); conservative direction.
- History point duplicated after a crash (`persist` flushes, then snapshots
  history; a sample in between is replayed on resume).
- `DataSink::flush` drops the rest of the taken batch if `writer.push` errors
  (`sink.rs:374-385`); no trigger found today.
- The reactor process can rewrite the supervisor-owned current-experiment
  pointer (`storage/experiment.rs:251-277`); several reactors starting at once
  share one `.tmp` name.
- Supervisor: `end_experiment` writes `ended` without `current`
  (`supervisor.rs:1185-1188`), so a concurrent name change can write the file
  back without it; the experiment is "un-ended" at the next supervisor start.
- Supervisor: a poisoned `exp_op` is treated like "busy"
  (`supervisor.rs:689`), which disables reconciliation for good.
- Supervisor: rescans queue on `scan_op` without coalescing; N clicks run N
  full bus scans.
- Supervisor: a reactor (re)starting during `end_experiment` can rejoin the
  experiment being ended (suspected).
- RPC client: the wait for `Link.state` is outside the call's timeout
  (`client.rs:145, 181`); bounded in production by connect ≤ 1 s per queued
  caller.
- Web: semaphore acquires have no timeout (`backend.rs:74, 91`); ten slow
  holders on one reactor queue a manual stop behind them. The legacy config
  edit is an unserialised read-modify-write.

---

## 4. Arguments for what is safe

### 4.1 HAL: no deadlock among core locks

Every acquisition site of `L_state`, `L_wd` and `L_exec` was listed and
respects `L_state < L_wd < L_exec`. Nothing holding `L_exec` takes another
HAL lock; the watchdog loop closes each `L_wd` block before taking `L_state`;
the clock and the backends never call back into the core. `L_state` is never
held across a backend call, a clock wait or a one-shot wait. The
temporary-lifetime cases were checked one by one (`if self.lock().x {`,
`let info = self.lock().jam_slot(..)`, the two `if let … = self.lock()…`
blocks that only touch `dirty`, and `request_pass(&mut inner.lock(), ..)`).

### 4.2 HAL: no lost wake-up; every waiter is woken

- Executor idle loop: `signal.take()`, drain the queue, then wait. `push`
  enqueues under `L_exec` and raises afterwards, so a raise after the drain
  ends the wait at once.
- One-shot: the value is set under its mutex, then the signal is raised and
  never lowered; waiters re-check in a loop.
- A job's `Reply` either sends or its `Drop` sets `Unavailable`. `push` and
  `run` check `stopped` under `L_exec`, so no job is enqueued after the drain.
- Bus: `recovering` is set and cleared under the mutex, `notify_all` under the
  mutex, waiters use a predicate loop.

### 4.3 HAL: the safe value wins

- Lease expiry, release, force-release and TTL versus an in-flight write: the
  safety transition removes the desired value and marks the resource dirty
  under `L_state`. The job's record step re-checks readiness and the lease
  under `L_state`; on failure it marks dirty and requests a pass. Jobs on one
  slot are serial, so the front-of-queue pass runs after the in-flight write
  and writes 0.
- Interlock trip versus an in-flight heater write: the record step now
  re-checks `heater_allowed()` (`ops.rs:288`, B6 fix), safes HEAT and the
  queued pass writes 0.
- A job finishing after a fault cannot re-insert bookkeeping (`is_ready()`
  check in the record step).
- The watchdog thread cannot be blocked by the bus: its gate touches only
  `L_state`, `L_exec`, `Bus.track` and the pin mutex. A hung ioctl makes the
  executors stuck after 5 s, the gate fails, power is cut. A thread that held
  `L_state` for ever would also stop the toggling, which is the safe
  direction.
- Shutdown: server stopped → all-off at the front of each queue, waited →
  stop raised → watchdog thread drives the pin low → executors joined. It can
  hang only behind a hung executor job; then the watchdog stops toggling and
  the reactors lose power. A second signal calls `_exit(1)`. With the watchdog
  disabled, a hung or failed all-off leaves outputs on.

### 4.4 Reactor: no deadlock, no missed stop

- Script and monitor threads never take `host.inner`. They take `Slot.status`,
  `Slot.timers`, `ctx.run`, `ctx.state` one at a time, except `timers → base`.
  API paths nest only `inner → status → timers`. With the B4 fix
  (`host.rs:730-738`) no pair is inverted.
- No Rhai native function runs script code or another native while holding a
  `ctx` lock. Store hooks run after the store locks are released, so a hook
  may call back into the store.
- Stop: `request_stop` sets the flag, then raises `stop_sig` and `wake`. The
  idle loop clears `wake`, then checks `stopped()`, then waits on the
  level-latched signal; `sleep` waits on `stop_sig`, which is never cleared.
  Every interleaving ends the wait. The monitor and adapter threads use the
  same clear-then-check pattern, as does the maintenance thread.
- Join is bounded by the HAL RPC deadlines (2/3/10 s + 250 ms) and
  `measure_od` (≈ 16 s healthy).
- Store ownership: the owner check and the write happen under one write lock,
  so there is no check-then-act gap; a late write after release is rejected.
- No output is re-applied after release and left on: each adapter pass first
  reconciles leases against current ownership, then reads desired values; a
  release during a pass raises `wake` after the pass's `clear()`, so the next
  pass runs at once and releases the lease. Residual: C9.
- Lifecycle transitions all happen under `life`; maintenance only `try_lock`s
  it. `host.stop()` under `life` cannot deadlock because script threads never
  touch `life` or `status`.
- Script and adapter threads never wait for the disk: `sink.fast` is never
  held over I/O.
- Records: `seq`, `t_wall`, `t_exp`, `tentative` and `segment` are assigned
  in one `fast` critical section, and `confirm()` is one such section, so no
  record is stamped half-corrected.
- A checkpoint never claims more than is durable: `flushed` is stored only
  after file fsync, rename and directory fsync returned Ok, and `persist`
  reads it after the flush.

### 4.5 Supervisor

- Order as in §2.3; nothing takes `current`, `reactors`, `r.op` or `hal_op`
  while holding `r.inner`, `hal_child` or `trust`. Shutdown takes `r.op` one
  reactor at a time and `hal_op` only after releasing them.
- Shutdown versus spawn: `stopping` is set before the reactor snapshot and
  re-checked under `hal_op`/`r.op`, which shutdown takes before taking the
  process. Remaining hole: B16(a).
- Poll thread versus `restart_reactor`: the restart resets `failures` and the
  state under `r.inner`, so a stale failed poll cannot kill the new process.
- PID reuse: signals go only to un-reaped children; for adopted children the
  window without a start-time re-check is about 2 s.

### 4.6 RPC bridge

- The blocking facade never calls `block_on`. The future runs on another
  runtime's workers and the caller waits on a std channel. All four calling
  contexts are legal: plain thread; `spawn_blocking` thread (helper runtime);
  async worker (helper runtime + `block_in_place`); current-thread runtime
  (helper runtime, bounded by the timeout).
- Every call is bounded by deadline + 250 ms plus connect ≤ 1 s; exception in
  C17 (`Link.state` wait).
- Reconnects are serialised; a stale failure cannot tear down a newer
  connection (generation check). The RPC layer itself never retries.
- No runtime is dropped inside an async context. If the facade's runtime
  goes away, the caller gets `Unavailable`.
- Deadlines are `Instant`-based, so `confirm_time`'s `clock_settime` does not
  disturb calls in flight.
- Web: no std guard across `.await`; no handler holds one semaphore while
  waiting for another.

### 4.7 Clock (read by me in full)

- **Real clock.** `Signal::wait_real` is a predicate loop on the signal's
  mutex. `raise` sets the flag under that mutex and notifies after unlocking,
  so a wake-up cannot be lost.
- **Virtual clock, signal waits.** `wait_until` takes the clock lock, then
  registers its waker with the signal (`add_waker` returns the flag under the
  signal lock). A raise before registration is seen as `raised`; a raise after
  it calls the waker, which blocks on the clock lock until the waiter has
  pushed its `Waiter` and is inside `cv_wake.wait`. A waker that fires after
  the wait already ended finds no matching `seq` and does nothing.
- **Lock order.** `clock.state → Signal.state` (registration). `raise` calls
  wakers after releasing `Signal.state`, so there is no reverse edge.
- **Auto-advance.** Time moves only in `auto_step` and `drive`, both under
  the clock lock, and only when `running == 0` (and no `Hold`). A participant
  woken by a signal or deadline is counted running in `complete()`, inside
  the same critical section that wakes it, i.e. before the raiser continues.
  So time cannot advance while a woken participant has not yet run. A
  participant blocked on a std mutex, a channel, a join or an RPC counts as
  running, which only holds time back.
- **Thread start.** New participant threads are covered by a `Hold` (HAL) or
  a registration handshake (`reg_rx.recv`, control) so time cannot jump
  between spawn and registration.
- **Rule to keep.** A participant must not block on something that only
  virtual time can release without going through the clock: e.g. joining a
  thread that is inside the uninterruptible `clock.sleep` of `measure_od`
  (`adapters/measure.rs:148`). `ScriptHost::stop` documents this and
  `chibioctl/src/scripttest.rs:262-277` handles it by advancing from a
  non-participant. `first_start`'s error path (`coordinator/mod.rs:1433`) can
  call `host.stop()` on the maintenance participant; this matters only on a
  virtual clock and needs a script already inside `measure_od`.
- Work handed over by a non-participant thread (an RPC thread pushing a job)
  is not synchronised with virtual time unless the caller holds a `Hold`. That
  is by design and affects tests only.

---

## 5. Recommended invariants and conventions

1. **Document the lock order per process** (the three orders in §2) at the
   top of `hal-core/src/lib.rs`, `coordinator/mod.rs`, `runtime/host.rs` and
   `supervisor.rs`.
2. **Debug-build lock-rank check.** A thread-local "highest rank held" in the
   `lock()` helpers that panics on an out-of-order acquisition. It would have
   caught B4 and keeps §2 true mechanically. The same thread-local can assert
   "no `L_state` held" in `Inner::wait`, `OneShot::wait_*` and the backend
   entry points, as `gpio::sleep` already does for the bus lock.
3. **`Inner.status` (reactor) is a leaf.** Never take another lock under it
   (C1).
4. **No lock across a HAL RPC** in the adapters, or at least nothing that a
   status or script path needs (C1).
5. **"May be hot" is cleared only by a confirmed off, a successful init or a
   completed power cycle**, never by a slot-kind update (C2).
6. **No mutating HAL op starts after its request deadline** (C4).
7. **After a job sees `BusJam`/`Mux` it makes no further call on that slot**
   (C10).
8. **Release ownership before joining** when stopping scripts (C7).
9. **One live process per device**: never spawn while the old process is not
   confirmed dead (C12, B8).
10. **Virtual clock**: a participant never blocks on another thread's
    virtual-time progress except through `Clock::wait_until`.

## 6. Recommended tests

| For | Test |
|---|---|
| C1 | Fake `Reactor` whose `renew` blocks 3 s with a lease held: `Coordinator::status()` returns within 100 ms and `poll_device` still updates `hal_ok`. |
| C2 | Sim: slot jams with HEAT on and `emergency_off` failing; re-probe returns the ID, `init` jams again. Assert the power cycle happens. Same with a scan between probe and routing update. |
| C3 | Join a `running` checkpoint on a not-Ready device, `stop()`, make it Ready: state is Idle and no script thread started. |
| C4 | Block a sim slot executor for 4 s, call `run_pump` (3 s deadline): assert `Timeout` and that the pump never runs afterwards. Stick one executor, fire 600 timed-out `set_outputs`: `health` and `all_off` of another device still answer. |
| C5 | Virtual clock: shift by +3600 s in a loop while 1 s handlers fire and call `on(after(d))`; no handler gap above two periods, `after(d)` fires at `d`. |
| C6 | HAL fake where `health()` fails once and `info()` succeeds: the next poll retries `health()` and applies the real safety cap. |
| C7 | Script A blocked in a measure, script B owns the heater: `stop()` → heater duty 0 before A unwinds. |
| C8 | Report epochs 6, 5, 6 from three threads: exactly one re-apply, at most one extra `run_pump`. |
| C9 | `release` returns Timeout once: a retry or zero writes follow; output off well before lease expiry. |
| C10 | `FakeBus` select counter with a jam on the first transfer of `measure_spectrum`, `stop_pumps`, `read_temperatures`: no further select. |
| C11 | Gate fails during a `set_outputs` write (sim latency): bookkeeping not "on" during the pause; `all_off` during the pause writes or errors. |
| C12 | Fake reactor binary that ignores SIGTERM and is SIGSTOPped: `restart_reactor` returns an error and does not spawn. |
| C13 | `shutdown()` with `life` held by a blocked `join` returns within a bound; `start`/`stop` after `shutdown_run` are rejected and the checkpoint stays `running`. |
| General | HAL property test on the virtual clock: random interleavings of acquire, renew, release, `set_outputs(HEAT)`, lease/TTL expiry, stale trip, `all_off`, pause, with injected write latency. After quiescence plus two ticks the sim level equals the HAL's desired level, and HEAT is 0 whenever the interlock is locked or no live lease covers it. |
| General | Reactor stress on the system clock: `status()` at 1 kHz from four threads alongside start/stop cycles and a 10 ms handler, with a bound on status latency (regression test for B4 and C1). |
