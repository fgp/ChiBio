# Chi.Bio OS (Rust stack) — review of the timing constraints

Reviewed 2026-12-09 on branch `claude/chi-bio-rust-rewrite-1689bc`, working
tree including the uncommitted edits (script-liveness `STALL` check in
`runtime/host.rs`, the C6 fix in `coordinator/mod.rs`, the pid lock, the
shorter nested deadlines in `supervisor.rs`).

**The question.** Are the time-based constraints excessive? What do they
achieve, and do they make the system more robust, or less, because each one is
also a new way to fail?

**Short answer.**

- The constraints inside the HAL that guard a physical hazard (watchdog,
  heater/UV TTL, lease, pump run limit, thermal interlock) are not excessive.
  Most are loose compared with the physics, they run on the monotonic clock
  inside one process, and when they fire spuriously the result is "output off,
  re-applied a few seconds later". They add robustness. Three of them have a
  failure path that is out of proportion and should be restructured: the 5 s
  "stuck executor" rule (powers down *all* reactors), the periodic scan that
  can demote a running reactor on one failed probe, and stale-reading trips
  counting towards the heater latch.
- The liveness and housekeeping timeouts above the HAL are where the system
  loses robustness. Several of them turn a transient delay into a permanent
  state that only a person can undo: a script that overruns its period once is
  `Failed` for the rest of the run; three failed handler runs do the same; one
  failed 2 s poll pauses the run; the supervisor's liveness poll uses a call
  that blocks whenever the HAL is slow, and answers with SIGKILL. The legacy
  `app.py` had none of these and ran for years. It was fragile in other ways
  (no protection at all if a thread died), but a late cycle only printed
  "Experiment Cycle Time is too short!!!" and carried on.
- One concrete defect was found this way: the standard `cycle` script has a
  60 s deadline, but in chemostat mode with `chemostat_p1` ≳ 0.17 it sleeps
  longer than that by design (as legacy did), so the script fails for good on
  a legal parameter value (§2.3, T22).

**How this was done, and its limits.**

- Everything is from reading the code and docs. Marked **V** = I read the
  cited lines; **I** = inferred (from other code, from docs, or from general
  knowledge of the hardware).
- Nothing ran on the device. The likelihood estimates use the measurements in
  docs/VALIDATION.md (watchdog jitter, RPC latencies) and docs/RPC.md §10.
- One host experiment: `stir_spinup_follows_legacy_sequence` run 12 times in
  parallel with 64 busy-loop processes on the 16-core host. 2 of 12 runs
  failed, both at `leases_envelope.rs:404` (§5.1). An earlier sequential run
  under the same load failed 1 of 6.
- The kernel's I2C adapter timeout is not set by the HAL (no `I2C_TIMEOUT`
  ioctl in `chibio-hal/src/i2c.rs`, **V**); I assume the omap-i2c default of
  1 s per transfer (**I**).
- Thermal figures: no measured time constant exists in the repository. The
  simulator assumes 300 s (`chibio-sim/src/physics.rs:110`). The soak holds
  30 °C at 0.01–0.08 duty, so the heater is heavily over-sized and full duty
  is the hazard, on a scale of minutes, not seconds (**I**).
- Pump flow: legacy `RegulateOD` assumes about 4 ml/min at rate 1
  (`percent_per_min = 4*60/volume`), so 300 s of pumping is about one vessel
  volume (**I**).

---

## 1. Summary table

Verdicts: **keep**; **loosen** (new value given); **restructure** (replace the
mechanism); **remove**. "Spurious cost" is what a false firing does.

### 1.1 Safety backstops for physical hazards (HAL)

| # | Constraint | Value | Where | Guards against | Basis | Spurious cost | Verdict |
|---|---|---|---|---|---|---|---|
| T1 | Watchdog toggle | 50 ms high / 150 ms low | `chibio-api/src/safety.rs:55-57`, `hal-core/src/threads.rs` | reactors powered while the HAL is dead or hung | hardware (legacy values); reactors drop out ≈ 1.5–1.9 s after the last toggle | all reactors lose power | **keep** |
| T2 | `boot_wait` | 2 s | `safety.rs:59` | bus traffic before the reactors have power | legacy `time.sleep(2.0)` | none | **keep** |
| T3 | Heater TTL | max 120 s (test 30 s); adapter uses min(max, 30 s), refreshed every 10 s | `safety.rs:229,253`; `adapters/mod.rs:180-184` | heater left on by a dead client | generous vs. thermal scale of minutes | heater off until the next refresh (≤ 10 s + retry) | **keep** |
| T4 | UV TTL | max 120 s; adapter 30 s | same | UV left on | arbitrary, harmless | UV off briefly | **keep** |
| T5 | Lease | 30 s (1–120 s), renewed every 10 s, retry 2 s | `safety.rs:255-257`; `adapters/mod.rs:186-193` | any output held by a dead client | arbitrary, sensible | all outputs of the lease off, stirrer re-spins after re-acquire | **keep** |
| T6 | `max_pump_run` | 300 s | `safety.rs:252` | pump running on after its client died | loose: ≈ one vessel volume (I) | none (it is a cap) | **keep** |
| T7 | Interlock read interval / ~~stale rule~~ | 2 s / ~~6 s~~ (stale rule removed, see update) | `safety.rs:104-106,242-243`; `interlock.rs:181-214` | heating without a working IR sensor | far tighter than the physics needs, but cheap | heater locked ≥ 6 s (3 good reads) | **keep** the times; see T8 |
| T8 | ~~Heater latch~~ (removed, see update) | 3 trips in 30 min → manual reset | `safety.rs:249`; `interlock.rs:244-268` | a heater that keeps tripping | policy | **no heating until a person resets it** | **restructure**: stale-reading trips should not count (needs sign-off) |
| T9 | `safety_tick` | 250 ms | `hal.rs:499` | enforcement latency of TTL/lease expiry; backstop for pump stops and spin-up steps | arbitrary, sensible | none | **keep** as backstop. **Changed** (branch `rust-wp-hal-precise-timing`): pump stops and spin-up steps no longer wait for it, see §2.1 |
| T10 | Stirrer spin-up | 1.5 s, 0.75 s, 0.75 s | `safety.rs:38-48` | stir bar not catching | legacy | none | **keep**; each hold now timed from its own write, no step skipped |
| T11 | `executor_stuck_after` | 5 s in one job | `hal.rs:501`; `lib.rs:532-547` | hung I2C call: TTLs cannot be enforced on that slot | a legitimate job can take ≈ 3.7 s (REVIEW D6) | **all reactors power-cycled** | **restructure**: progress heartbeat per burst; until then 10 s |
| T12 | `bus_fault_after` / recover interval | 10 s / 1 s | `hal.rs:502`; `lib.rs:148` | unusable bus | arbitrary, sensible | all reactors power-cycled | **keep** |
| T13 | Failure count, I2C retries, mux reset pulse | 5 failures; 10/20/40 ms; 100 ms + 100 ms | `hal.rs:500`; `bus.rs:66-68` | dead chips, glitches | legacy / plan | one reactor Faulted until the next scan | **keep** |
| T14 | Jam quarantine back-off | 30 s, 60 s, 300 s | `lib.rs:141-145` | a jammed slot blocking the bus | arbitrary | none | **keep** |
| T15 | Controlled power cycle | 3 s off; pause grace `boot_wait` + 10 s; ≥ 10 min apart; 2 in 30 min → manual | `safety.rs:258`; `threads.rs:350`; `lib.rs:150-152` | heater on behind a jam | 3 s vs. measured 1.5–1.9 s drop-out | global ≈ 6 s outage | **keep** |
| T16 | Periodic scan + probe policy | supervisor rescan 60 s; probe = 3 immediate tries | `supervisor/main.rs:75`; `bus.rs:256`; `scan.rs:164-167` | hot-plug detection | none (legacy scanned once at start) | **a running reactor becomes Absent, run paused ≤ 60 s, re-init** | **restructure** |

### 1.2 RPC

| # | Constraint | Value | Where | Guards against | Spurious cost | Verdict |
|---|---|---|---|---|---|---|
| T17 | `FAST` | 2 s | `chibio-rpc/src/lib.rs:95` | callers hanging on a dead peer | depends on the caller: T25, T29 | **keep**, but fix the callers |
| T18 | `ACTUATE`, `TEMPERATURES` | 3 s | `lib.rs:98-100` | same | outcome unknown: outputs re-sent, **pump dose repeated** (C4); a handler failure strike | **loosen to 10 s** and add an executor-side deadline |
| T19 | `SPECTRUM` | 10 s | `lib.rs:102` | same | handler failure strike | **keep** |
| T20 | `MEASURE` | 30 s | `lib.rs:105` | same | UI call fails; the measurement still completes | **loosen to 60 s** (16 readings ≈ 23 s nominal) |
| T21 | `SCAN` 35 s, `LIFECYCLE` 15 s, `STOP` 60 s, `LONG` 120 s; connect 1 s; grace 250 ms; 32 in flight | | `lib.rs:107-112`; `client.rs:47,64`; `server.rs:39` | same | the request still executes later (C14) | **keep** |

### 1.3 Reactor process

| # | Constraint | Value | Where | Guards against | Spurious cost | Verdict |
|---|---|---|---|---|---|---|
| T22 | Handler deadline | `every(p)`: p; `after`: 600 s | `runtime/host.rs` `run_handler`; `runtime/mod.rs:93` | a wedged handler holding outputs | **script `Failed` for the rest of the run**, outputs released | **restructure**: overrun = warning + skipped ticks |
| T23 | `max_failures` | 3 consecutive runs | `runtime/mod.rs:94` | a script that cannot work | **same: terminal** | **restructure**: retry with back-off |
| T24 | `max_compute` | 1 s of *wall* time between blocking calls | `runtime/mod.rs:88`; `engine.rs:300-309` | endless loop in a script | a failure strike under CPU contention | **restructure**: thread CPU time, or 5 s |
| T25 | HAL poll → pause | 2 s interval; **one** failed `info()` pauses | `coordinator/mod.rs:184,576-668,724-733` | running handlers against a dead HAL | run paused ≥ 2 s, alert + two event records | **restructure**: debounce (3 failures or 6 s) |
| T26 | Script-liveness `STALL` (new) | 30 s | `runtime/host.rs` (uncommitted) | dead or deadlocked script thread with outputs renewed for ever (REVIEW D3) | script `Failed` (terminal) | **keep**, with a confirmation step |
| T27 | Flush / checkpoint | 60 s / 60 s | `storage/mod.rs:86-87` | data loss ≤ 60 s | none (errors are logged) | **keep** (or 5 min checkpoint, REVIEW §5) |
| T28 | Sampling 10 s, adapter retry 2 s, name refresh 30 s, `max_sleep` 3600 s, `min_period` 1 s | | `adapters/mod.rs:186-187`; `coordinator/mod.rs:148`; `runtime/mod.rs:95-96` | — | none | **keep** |

### 1.4 Supervisor, web, clock trust

| # | Constraint | Value | Where | Guards against | Spurious cost | Verdict |
|---|---|---|---|---|---|---|
| T29 | Liveness poll → SIGKILL | every 5 s, 6 failures (≈ 30–42 s); reactor: `status()`, HAL: `health()` | `supervisor/main.rs:78-82`; `supervisor.rs:375-425,626-660` | hung child process | reactor: run state since the last checkpoint lost (≤ 60 s), outputs off ≥ several s. HAL: **all reactors lose power** | **restructure**: poll `ping`; keep the count |
| T30 | Ready timeouts | HAL 120 s, reactor 600 s | `main.rs:84-89` | a child that never comes up | kill + respawn | **keep** |
| T31 | Respawn back-off | 1 s … 60 s, reset after 60 s uptime | `children.rs:175-200` | crash loops | up to 60 s without the HAL | **keep** |
| T32 | Terminate grace | restart 8 s; shutdown 45 s (reactors), 30 s (HAL); + 5 s after SIGKILL; systemd 120 s | `supervisor.rs:908,920,1032`; `deploy/chibio-control.service` | hanging shutdown | SIGKILL without the final checkpoint | **loosen** restart to 45 s; rest **keep** |
| T33 | Clock trust | loop 2 s; `timedatectl` ≤ every 30 s; step threshold 2 s; commit scan 60 s | `trust.rs:38-41`; `supervisor.rs:776-790` | wrong timestamps | log line only | **keep** |
| T34 | Web | entry cache 1 s; 10 permits; UI poll 2 s | `chibio-web/src/backend.rs:25-30` | overload | none | **keep** |

---

## 2. Detailed analysis

### 2.1 HAL safety backstops

**T1/T2 Watchdog (V).** The values are the legacy ones and the hardware
decides them. The risk of the constraint itself is a late toggle. Measured on
the device (VALIDATION §4, §6): period at most 221 ms under web load with load
average ≈ 2.8, against a drop-out of ≈ 1.5–1.9 s. That is a factor of about 7.
The thread is not real-time, so a stall of the whole process for more than
1.5 s (heavy swapping, SIGSTOP) cuts power; that is the intended direction.
One inferred weak point: HAL threads log with `tracing` to stderr while
holding the state lock (CONCURRENCY-REVIEW §2.1), and the watchdog's `gate()`
takes that lock every cycle. If journald ever blocks the pipe for more than a
second, the watchdog stalls. I did not find evidence of this; the soak shows
none. Legacy did the same toggle from a Python thread with no gating at all.

**T3/T4 Heater and UV TTL (V).** `set_outputs(HEAT > 0)` needs a TTL; the
adapter uses `min(max_heat_ttl, 30 s)` and re-sends the level after every
successful lease renewal (every 10 s; `adapters/mod.rs:746-754`). So the TTL
expires only after three missed refreshes. If it does, the heater is off until
the next successful refresh; with a thermal scale of minutes that costs a few
hundredths of a degree. The user's heater rules are met by the implementation
as far as timing goes: the test profile caps the TTL at 30 s and the cap is
enforced in validation (`safety.rs:347`). Implementation remarks only:

- The TTL bounds heating by a *dead* client. It does not bound heating by a
  client that is alive but wrong; that is what the interlock and T26 are for.
- REVIEW B18 stands: the stale rule restarts on every off→on transition, so
  on-pulses shorter than 6 s are never checked against a dead IR sensor.

Legacy had no TTL: `SetOutput(M,'Heat')` left the PWM at its last duty until
the next 30 s thermostat run, for ever if the thread died.

**T5 Lease (V).** 30 s with renewal at a third and a 2 s retry gives about
five attempts before expiry (each attempt can take up to 3.25 s). A spurious
expiry switches everything of that owner off, including the stirrer; the
adapter then gets `LeaseExpired`, re-acquires and re-applies (the stirrer goes
through its spin-up again). This heals itself within seconds and writes an
`outputs_reapplied` event only on epoch changes. The value is arbitrary but
well chosen: long enough that it never fired in the 6.7 h soak, short enough
that a killed reactor process leaves a stirrer or LED on for at most 30 s.

**T6 Pump run limit (V; flow I).** 300 s is not tight. It is roughly a whole
vessel volume, so it protects against flooding the bench only together with
the overflow tube. In practice the adapter requests `rate × period` (≤ 63 s
with the default period) per run, and that is the real bound when a client
dies. No failure path of its own.

**T7 Interlock timing (V).** The IR sensor is read every 2 s while heating;
no good read for 6 s trips. Both values are hard-capped in `safety.rs` and are
part of the user's safety contract, so I only comment on the implementation:

- The read is a job on the slot's executor. It waits behind whatever runs
  there. A spectrum job takes up to ≈ 1.9 s, ≈ 3.7 s with a retry (REVIEW D6);
  a jam on that slot costs one or more kernel timeouts. Two such jobs in a row
  with the heater on are enough for a stale trip although the sensor is fine.
  The margin is 6 s minus the longest job, i.e. about 2 s in the worst
  legitimate case. Likelihood on the device: low in normal operation (the
  cycle's four OD readings are separate jobs with 250 ms between them), real
  when the bus is retrying.
- A trip costs at least 6 s without heating (three good reads at 2 s). That is
  harmless.

**T8 Latch (V).** The third trip within 30 min latches, and then only
`reset_heater_lock` (a person) re-enables heating. For over-temperature and
implausible readings that is right. For stale readings it means that three
episodes of bus trouble in half an hour end temperature control for the rest
of an unattended run. The culture cools to ambient: safe, but the experiment
is lost. Recommendation: stale-reading trips clear on their own (as now) and
do not count towards the latch, or count only when they follow each other
without a good read in between. This changes docs/SAFETY.md §3.5, so it needs
the user's sign-off.

*Update (branch `rust-wp-hal-interlock-simplify`, 2026-12-09).* The user
decided to simplify the interlock; T7 and T8 no longer apply as described
above. The stale-reading and implausible-reading trips are gone (the heater
PWM runs in hardware and stays safe without reads; the thermostat script
handles sensor faults), and so is the latch (K6 and recommendation 7 are
moot). The only trip is over-temperature after three consecutive good reads
above the cut-off (`overtemp_reads`). The 2 s interlock reads remain for
that check; a delayed read now only delays the over-temperature check and
can no longer lock a healthy heater. docs/SAFETY.md §3 has the current rules.

**T9/T10 Safety tick and spin-up (V).** The tick sets the latency of every
HAL deadline (≤ 250 ms plus one job). The spin-up steps are applied on ticks,
so the legacy 1.5 s kick is 1.5–1.75 s on the device. No hazard, no failure
path. The tests that assert these windows are the problem, not the constraint
(§5).

*Update (branch `rust-wp-hal-precise-timing`, after this review).* For pump
runs the tick was not harmless after all: realistic chemostat doses are
0.03–1.3 s (docs/SCRIPT-SLEEPS.md §4), so "≤ 250 ms plus one job" meant
over-doses of 100 % and more. Now:
- the safety thread sleeps until the earliest pump end or spin-up step (and
  is woken when a new one is recorded) and fires it at once; the 250 ms tick
  remains for lease/TTL expiry and as the backstop for these deadlines;
- a pump run is timed from the end of the write that switched it on; each
  spin-up hold is timed from the end of its own write, one step per firing,
  so no level is skipped when the executor is late;
- queued safety passes run between the shots of a multi-shot spectrum job.
Stop latency: a few ms normally (exact in virtual time,
`tests/precise_timing.rs`); during a multi-shot spectrum at most one shot;
**inside a single shot still up to its remainder (≈ 0.9 s at 255 steps)**.
OD and FP readings are single shots, so this last case needs a
`SlotBackend` change (urgent writes during the integration wait, or a
start/collect split), which is open. docs/SAFETY.md §2 has the details.

**T11 Stuck executor (V).** `gate()` fails when any executor has been inside
one job for more than 5 s; the watchdog then stops and every reactor loses
power. The hazard is real: a job hung in an ioctl blocks the front-of-queue
safety passes of that slot, so its TTLs and pump stops cannot be enforced.
But the rule measures the wrong thing. It measures the length of a job, not
the absence of progress:

- A legitimate job can take ≈ 3.7 s (two shots, each with one retry). The
  margin is 1.3 s.
- A job that meets a jam and keeps selecting the slot (CONCURRENCY-REVIEW
  C10: the spectrum restore loop, `stop_pumps`, `read_temperatures`) pays one
  kernel timeout (≈ 1 s, I) plus a mux reset (≥ 200 ms) per select. Four or
  five selects exceed 5 s.
- CPU starvation alone will not do it: jobs are I/O-bound and VALIDATION
  shows scheduling delays of tens of ms.

The cost of a false positive is the largest of any constraint here: all
reactors off for the stuck time plus `boot_wait` plus re-initialisation; every
run pauses, every reactor process re-applies, stirrers spin up again, and
pump doses can be repeated (C8). One bad reactor takes the others down, which
is what the per-slot quarantine was built to avoid.

Recommendation: let the executor record a heartbeat after every completed bus
burst (and around the deliberate integration sleep, ≤ 0.92 s). "Stuck" is then
"no heartbeat for 5 s while a job is active". A kernel timeout returns after
≈ 1 s, so only a truly hung call trips it. Together with the C10 fix (leave
the loop on `BusJam`/`Mux`) the false-positive path is gone. If that is not
done soon, raise the threshold to 10 s: the hung-ioctl case is bounded by the
lease and TTL bookkeeping only after the power is cut, so 5 s more exposure
matters little against a 30 s TTL.

Legacy: after 20 failed multiplexer attempts it switched the watchdog off and
exited the process (`I2CCom`). So legacy also powered everything down, but
only after repeated *failures*, never because something was slow.

**T12–T15 (V).** Sensible and mostly unreachable in normal operation. Notes:

- `powercycle_off_s` = 3 s against a measured drop-out of 1.5–1.9 s leaves
  1.1 s. Enough, but this is the one value that depends on a hardware
  measurement made once; it deserves a line in VALIDATION.md.
- The pause grace (`boot_wait` + 10 s, `threads.rs:350`) is armed once, at the
  first failed gate (`state.rs:570-585`). If the watchdog stays off longer
  than that (a bus fault that takes > 12 s to clear), the scheduled power
  cycle fires while the power is already off. It only extends the off time by
  ≤ 3 s. Harmless, but the log then shows a "CONTROLLED POWER CYCLE" that did
  nothing.

**T16 Periodic scan (V).** The supervisor asks for a full scan every 60 s
(`scan_loop`). For a Ready reactor the probe is three immediate reads of the
internal thermometer with no back-off (`bus.rs:256`). Three NACKs give
`Probe::Empty`, the slot becomes Empty and the device Absent
(`scan.rs:164-167` and the "no longer found" block). Since 2cbdc80 an all-off
is attempted, which is right for safety. For robustness it means: once a
minute, every running reactor is exposed to "one bad millisecond makes it
Absent". The run pauses, and the reactor comes back at the next scan (up to
60 s later) with a re-initialisation and a new `boot_epoch`. Over four weeks
that is about 40 000 probes per reactor. The soak saw 0 transient errors in
about 800 probes, which says the rate is low, not that it is zero.

The HAL already has a better detector for a dead reactor: five consecutive
failed operations (T13), and a running reactor is exercised every 2–10 s.
Recommendation: a periodic scan must not demote a Ready device on one probe.
Either skip the probe for Ready devices that had a successful operation in the
last few seconds, or require two consecutive scans to agree before Absent.
Requested scans (the button, `reset_fault`) may stay strict. Legacy scanned
once at start-up and on request only.

### 2.2 RPC deadlines

Measured cost of a call on the device: 1.6–4 ms (RPC.md §10); `chibioctl`
round trips ≤ 318 ms at load average 4 including process start (VALIDATION
§5). Against that, a 2 s deadline has a margin of two orders of magnitude *for
calls answered from memory*. The deadlines become a problem in two cases.

**T17 `FAST` (V).** Sound as a number. Two users turn it into something
bigger:

- The supervisor's liveness poll calls the reactor's `status()`, which is not
  answered from memory: it holds the status lock and waits for the adapter
  lock, which the adapter thread holds across its HAL calls
  (CONCURRENCY-REVIEW C1; `control.rs:44-60`, still present). So `status()`
  times out exactly when the HAL is slow. See T29 and cascade K1.
- The reactor's `poll_device` treats one timed-out `info()` as "HAL down" (T25).

**T18 `ACTUATE`/`TEMPERATURES` = 3 s (V).** These calls queue on the slot's
executor behind the running job. The longest legitimate job is ≈ 3.7 s, so
the deadline is *shorter than the worst legitimate wait*. VALIDATION §6
already shows the effect: "measure temperatures" p99 913 ms, max 1040 ms
against a 74 ms median, i.e. one spectrum job in front. What a timeout causes:

- `set_outputs`, `renew`: classified `Ambiguous`, sent again 2 s later.
  Harmless (idempotent).
- `run_pump`: the first request still runs when the executor gets to it, and
  the adapter sends a second one. The pump runs longer than asked (C4).
- `read_temperatures` from a script: the handler throws; one strike towards
  T23. The thermostat needs this call every 30 s.

The deadline buys nothing here: the server never abandons actuator calls, so
the client only stops waiting for an answer that still arrives. Recommended:
10 s for both groups (longest job + own work + margin; still far below the
30 s lease), and pass the deadline into the executor so that a mutating job
whose deadline has passed is *not started* (C4's fix). Then `Timeout` means
"did not happen" and the adapter need not guess.

**T19–T21 (V).** `SPECTRUM` 10 s against ≤ 3.7 s plus queueing is fine.
`MEASURE` 30 s is thin: `measure_od(16)` is 16 × (≈ 1.17 s + 0.25 s) ≈ 23 s
without any queueing, and the UI's calibrate path uses it. 60 s costs nothing.
`LIFECYCLE` 15 s and `STOP` 60 s are user-facing; their weakness is not the
value but that a request that timed out while queued still executes later
(C14), so the user sees "timeout" and then the action happens.

Nested deadlines, the REVIEW B11 concern: both instances are fixed in the
working tree (**V**): supervisor `health` calls the HAL with 800 ms inside the
caller's 2 s (`supervisor.rs:999`), and `create_experiment` joins with 10 s
inside its 15 s (`supervisor.rs:1114`). 800 ms is enough (HAL `health` p99
3.5 ms on the device) and the cost of missing it is only a "HAL not
reachable" banner for one poll.

### 2.3 Reactor process: scripts

**T22 Handler deadline (V).** A run that is still going when its deadline
passes fails the script at once: `fail()` marks it `Failed`, releases its
ownership (outputs go safe) and stops the thread (`host.rs` `run_handler`, the
`deadline` branch, and the monitor thread). SCRIPTING.md §7: "A failed script
stays failed across restarts until the run is stopped and started again."
For `every(p)` the deadline is `p`.

What it guards against: a handler wedged in a native call, holding outputs
that the adapter keeps renewing. That hazard is real (heater at its last duty,
pump rate kept). But the rule as written also catches "legitimately slow",
and the standard script shows it:

- `cycle.rhai` has `PERIOD = 60` and the handler does: 5 s settle, 4 OD
  readings (≈ 5.5 s), temperatures, up to three FP measurements (≈ 1–3 s),
  regulation, then `sleep(pump2.period * |p2| + 0.5)` with `pump2.period`
  = 63 s by default (legacy `cycleTime * 1.05`).
- Turbidostat: `p1 ≤ 0.02`, so `p2 ≤ 0.15`, flush cycles 0.25: the sleep is
  ≤ 16.3 s and the run takes ≈ 30 s. Fine.
- Chemostat: `p1 = chemostat_p1` (option range 0–1), `p2 = 4·p1 + 0.07`
  clamped to 1. With `chemostat_p1 = 0.17`, `p2 = 0.75` and the sleep is
  47.8 s; the run is ≈ 60 s. Anything above that exceeds the deadline on the
  first regulated cycle, and the script is `Failed`: stirrer off, pumps off,
  no OD, for the rest of the run. Legacy with the same setting sleeps the same
  time, prints "Experiment Cycle Time is too short!!!" and starts the next
  cycle late (`app.py` 2284-2292).

I traced this in the script and the runtime (**V**) but did not run it.

A second detail: the deadline branch is taken before the "paused" check, and
the monitor fails overdue handlers without looking at the pause flag. So a
handler that is slow *because* the HAL is unavailable is failed for good,
while ordinary errors during a pause are deliberately not counted.

Recommendation: split the two meanings.

- *Overrun* (the handler is making progress, i.e. it returns from native
  calls, but takes longer than its period): finish the run, record a
  `script_overrun` warning, and fire the next run when it ends; `ev.missed`
  already tells the script how many ticks were skipped. This is the legacy
  behaviour.
- *Wedged* (no return from a native call for longer than that call can take):
  this is what the monitor should fail. The native calls all have their own
  bounds (RPC deadlines; `sleep` ≤ 3600 s and interruptible), so "inside one
  native call for longer than its deadline plus a margin" or "no native-call
  boundary crossed for N s" is a precise test. `STALL` (T26) already covers
  the thread between handlers.
- Keep a hard upper bound as a last resort if wanted, e.g. 10 × period, at
  least 600 s (the `after` value).

**T23 Three failed runs (V).** Three consecutive handler errors make the
script `Failed`, also terminal. For the thermostat that is 90 s of the IR
sensor not answering (the script throws on `t.ir == ()`), or three
`read_temperatures` timeouts in a row (T18). After that there is no heating
until a person restarts the run. For a multi-week unattended experiment this
converts a 90 s disturbance into a lost run. Legacy kept using the previous
values and carried on; when the bus was really dead it exited the process.

The first half of the rule is right: a failing script must not keep outputs.
The second half (never try again) is the robustness loss. Recommendation: on
the third failure release ownership as now, then retry the script with a
back-off (1 min, 5 min, 15 min, then every 15 min), each retry starting from
the last committed `state`. Keep the alert and the `script_failed` record. A
script that fails at load time or with a compile error stays terminal.

*Update 2026-12-09:* the thermostat no longer throws on a missing IR
reading. On a missing or implausible reading it keeps heating with the
integral term, lowered by 0.02 per run, and logs the fault
(`thermostat.ir_faults`); the HAL keeps only the over-temperature cut-off.
So an IR outage no longer fails the script. The retry recommendation still
applies to other script failures.

**T24 Compute budget (V).** `max_compute` is 1 s between two blocking calls,
measured with `Instant` (wall time), checked every 1024 operations
(`engine.rs:300-309`). On the single core with other processes busy, a handler
that needs 200–300 ms of CPU can take more than 1 s of wall time; VALIDATION
ran at load average ≈ 4. The standard scripts compute for a few ms, so the
risk is with user scripts. The operation limit (1 000 000) already bounds
compute deterministically; the wall-time limit adds only the load dependence.
Recommendation: measure thread CPU time (`CLOCK_THREAD_CPUTIME_ID`), or raise
the wall limit to 5 s. An overrun is one strike (T23), not an immediate fail.

**T26 `STALL` (V, uncommitted).** The monitor fails a script whose thread has
been between handlers (`Busy`) for 30 s, or is 30 s late for a timer, or has
ended. This closes REVIEW D3: without it a dead or deadlocked script thread
keeps its outputs renewed for ever, and for pumps there is no other backstop.
Worth having. The work between handlers takes microseconds and never touches
the disk, so only a deadlock or a frozen process reaches 30 s. Two remarks:

- After the whole process was frozen for more than 30 s (SIGSTOP from a
  debugging session, a swap storm), script threads and the monitor become
  runnable together. If the monitor runs first it sees `Waiting(due)` with
  `now ≥ due + 30 s` and fails every script that had a timer due in the gap,
  although nothing is wrong. Fix: when a limit has passed, the monitor waits a
  short confirmation time (1–2 s) and fails the script only if the phase is
  still the same value. That is a progress check, not a second timeout.
- The handler deadline has the same exposure (a handler in `sleep` whose
  deadline passed during the freeze).

The 30 s itself is arbitrary and fine; it should not be shorter than the
lease, and it is not.

### 2.4 Reactor process: coordinator, adapters, storage

**T25 HAL poll (V).** The maintenance thread calls `reactor.info()` every 2 s.
On any error other than `Absent`, `hal_ok` is set false at once
(`coordinator/mod.rs:654-660`), `housekeeping` pauses the run, raises an alert
and writes `device_unavailable`. With the C6 fix (in the working tree) the way
back needs both `info()` and `health()` to succeed at the next poll. So one
2 s timeout costs: no new handler runs for ≥ 2 s, two event records, a dirty
checkpoint, and an alert in the UI. It does not touch the outputs (the adapter
thread keeps renewing on its own). That is cheap, but it is noise that looks
like a fault, and a handler that was due in the gap runs late.

`info()` is answered from HAL memory, so a spurious timeout needs the HAL
process or the RPC runtime to stall for 2 s. Unlikely alone; plausible during
the same episodes that cause K1 and K2. Recommendation: require three
consecutive failures (≈ 6 s) before pausing. `Unavailable` from a refused
connection (HAL really gone) may pause at once; `Timeout` should not.

The same thread then calls `poll_trust` (supervisor `time_status`, 2 s) and,
on reconnect, `health` (2 s). With a hung peer one maintenance round can take
6 s, which delays flush and checkpoint by that much. Acceptable.

**T27 Flush and checkpoint (V).** 60 s each. The exposure is ≤ 60 s of
records and script state after a kill or power loss; legacy wrote its CSV row
once per 60 s cycle without fsync, so this is no worse. A failed or slow
write only logs; script and adapter threads never wait for the disk
(CONCURRENCY-REVIEW §4.4). No failure path through timing. REVIEW §5 proposes
a 5 min checkpoint to cut flash writes; from the timing side that is fine,
the standard scripts tolerate a repeated cycle.

**T28.** The 10 s temperature sampling, 2 s adapter retry and 30 s name
refresh have no failure path. `min_period_s` = 1 s together with T22 means a
1 s handler has a 1 s deadline, which a single queued `read_temperatures`
can exceed; one more reason to change T22.

### 2.5 Supervisor

**T29 Liveness polls (V).** Every 5 s the supervisor calls `health()` on the
HAL and `status()` on each reactor, each with the 2 s `FAST` deadline. Six
failures in a row (about 30–42 s) and the child gets SIGKILL.

- *What it guards against:* a hung process. For the HAL that is a liveness
  matter only: a HAL that is hung as a whole stops toggling and the reactors
  lose power anyway; a HAL whose RPC side is dead still expires leases itself.
  For a reactor it is also liveness: its leases run out in the HAL within
  30 s whatever the supervisor does.
- *Cost of a false positive, HAL:* SIGKILL, so no all-off; the watchdog stops,
  every reactor loses power, the HAL is respawned after the back-off (1 s the
  first time, up to 60 s after repeated exits), then `boot_wait`, scan,
  re-initialisation, and every run re-applies its outputs.
- *Cost of a false positive, reactor:* SIGKILL, so no final checkpoint. Up to
  60 s of script state and unflushed records are lost; the new process
  force-releases the old leases (everything off), reads the record stream and
  resumes.
- *Likelihood:* HAL `health` is cheap and abandonable; six misses in a row
  need a truly stuck HAL or an exhausted blocking pool (C4). I consider a
  false kill of the HAL unlikely. The reactor poll is different: `status()`
  blocks behind the adapter's HAL calls (C1). With a slow or hung HAL every
  poll can time out, and then the supervisor kills the healthy reactor
  processes at about the same moment it kills the HAL (K1).

Recommendation: poll `ping()` (answered without any lock that a HAL call can
hold; `control.rs` `ping`) for liveness, and fetch `status()` separately for
display and reconciliation without counting its failures. Fix C1 as well.
Keep 6 × 5 s; with a trustworthy probe it is a reasonable patience. Send
SIGTERM first with a short grace before SIGKILL for reactors, so that a
process that is slow but alive writes its checkpoint.

**T30/T31.** The ready timeouts are generous (the reactor one was raised to
600 s because joining a long experiment reads its records first, B7). The
back-off is conventional. One interaction: after repeated HAL exits the
back-off reaches 60 s, and for that time all reactors are unpowered. That is
the right trade for a crash loop.

**T32 Terminate grace (V).** Shutdown gives the reactors 45 s in parallel,
then the HAL 30 s, each plus 5 s after SIGKILL: at most 85 s, inside systemd's
120 s. `restart_reactor` gives only 8 s. A reactor's shutdown first stops the
scripts, which joins their threads; a script inside `measure_od(16)` or a HAL
call needs up to ≈ 16 s (CONCURRENCY-REVIEW §4.4), then the final checkpoint
is written. So a user-requested restart during a measurement ends in SIGKILL
and loses the final checkpoint. Use the same 45 s. (C12, spawning although
the old process did not die, is a separate bug.)

**T33 Clock trust.** Polling only. A wall-clock step > 2 s is logged; trust
changes never block operations (SAFETY §9). All HAL and runtime deadlines use
the monotonic clock (**V** for `MonoTime`/`Instant` in the HAL, the adapters
and the RPC client), so `confirm_time` and NTP steps cannot fire any timeout.
The one missing bound is the opposite problem: `timedatectl` is run without a
timeout (C17).

### 2.6 What legacy did, in one place

| Concern | Legacy `app.py` | Rust stack |
|---|---|---|
| Watchdog | 50 ms / 150 ms from a thread, never gated | same timing, gated on HAL health |
| Heater | set every 30 s, stays at last duty for ever | TTL 30 s, lease, interlock, latch |
| Pumps | a thread sleeps `Ontime`, then switches off | HAL stops the pump itself; ≤ 300 s |
| Slow cycle | warning, next cycle late | script `Failed`, terminal (T22) |
| Failed measurement | fake value or retry, cycle continues | handler error; 3 in a row terminal (T23) |
| Bus failure | 20 tries, then watchdog off and `os._exit` | per-slot fault and quarantine; global only on mux fault or stuck executor |
| Process hang | nothing; outputs stay as they are | leases/TTL expire; supervisor kills |
| RPC | none (one process) | deadlines on every call |

Legacy had no protection against its own death and almost no way to fail by
being late. The new stack protects against death well and has acquired
several ways to fail by being late. The first is the purpose of the rewrite;
the second is not required by it.

---

## 3. Cascades

Each was traced in the code (**V**) unless a step says otherwise.

**K1 — slow HAL → reactors killed.** A slot executor is busy or hung → the
adapter thread sits in a HAL call (≤ 3.25 s each, up to four passes) holding
the adapter lock → `status()` holds the status lock and waits for the adapter
lock (C1) → the supervisor's poll times out at 2 s → after six polls SIGKILL
of the reactor process → no final checkpoint; restart reads the whole record
stream (B7). If the HAL is hung as a whole, its own six `health` failures
expire at about the same time, so HAL and all reactors are killed together.
Whether six in a row are reached with a merely slow HAL is not established
(the adapter releases the lock between steps). Fix: T29 (poll `ping`), C1.

**K2 — one long job → all reactors power-cycled.** A job exceeds 5 s (jam
with repeated selects, C10; or a spectrum with retries behind a kernel
timeout) → `gate()` fails → watchdog stops → every reactor loses power →
pause, `Unavailable` to all clients → every reactor process pauses its run →
watchdog resumes, `boot_wait`, forced re-initialisation, `boot_epoch` + 1
everywhere → every adapter re-applies; stirrers spin up; pump state is cleared
and doses can repeat (C8). If the re-initialisation of a slot that had the
heater on fails, the grace expires and a *second*, controlled power cycle
follows. Fix: T11 and C10.

**K3 — queueing → timeout → repeated dose or failed script.** A job of > 3 s
is ahead on the executor → `run_pump` times out at the client but runs later;
the adapter sends it again (C4) → extra medium. Or `read_temperatures` times
out in the thermostat handler → strike; three strikes → thermostat `Failed`
→ heater released for the rest of the run (T23). Fix: T18, T23.

**K4 — one failed poll → pause.** `info()` times out once → `hal_ok` false →
run paused, alert, event → next poll needs `info()` and `health()` (C6 fix) →
resume, second event, checkpoint. A handler that is in flight and becomes
slow for the same reason can pass its deadline meanwhile; the deadline ignores
the pause and fails the script for good (T22). The example in the task (C6:
`health()` timed out on reconnect and the outputs were not re-applied) is
fixed in the working tree: `hal_ok` now stays false until `health()`
succeeded (`coordinator/mod.rs:585-597`). Fix for the rest: T25, T22.

**K5 — periodic scan → Absent → pause → re-init.** Three NACKs on the 60 s
scan → device Absent, all-off → the reactor's poll sees Absent → run paused →
next scan (≤ 60 s) finds it → `init`, `boot_epoch` + 1 → resume and re-apply.
If the all-off failed, the slot is unconfirmed and a controlled power cycle of
all reactors follows after the remaining TTL (SAFETY §6.7). Fix: T16.

**K6 — stale trips → latch.** Three stale-reading trips within 30 min (bus
retries, long jobs with the heater on) → latched → heating refused until a
manual reset. The thermostat script keeps running and keeps being refused.
Fix: T8.

**K7 — HAL killed → global outage with back-off.** The supervisor kills the
HAL (T29) or it exits → watchdog stops → all reactors unpowered for the
respawn back-off (1 s, growing to 60 s if it happens repeatedly within 60 s
of uptime) → the HAL starts with a fresh lease id space → every adapter gets
`LeaseExpired`, re-acquires and re-applies. By design; listed because every
other cascade that ends in a HAL kill inherits it.

**K8 — restart request → lost checkpoint.** `restart_reactor` during a
measurement → 8 s grace too short → SIGKILL → resume from a checkpoint up to
60 s old (T32).

**K9 — process freeze → all scripts failed.** Reactor process stopped for
> 30 s → on continue the monitor may run before the script threads → `STALL`
and handler deadlines fail the scripts for good, although the HAL had already
made everything safe by lease expiry (T26).

No cascade was found in which a timeout leaves an output *on*. They all fail
in the safe direction for the hardware and in the expensive direction for the
experiment.

---

## 4. Recommended changes, by priority

1. **Script failure policy (T22, T23).** A deadline overrun becomes a warning
   with skipped ticks; "wedged" is detected per native call; a failed script
   releases its outputs and is retried with a back-off. Until then, at least
   give `cycle.rhai` a period-independent bound, or cap the pump2 wait so the
   handler fits (this changes legacy behaviour for `chemostat_p1` > 0.17 and
   needs the user's decision). Changes docs/SCRIPTING.md §7.
2. **Supervisor liveness on `ping`, and fix C1 (T29, K1).** Stops healthy
   reactors from being killed because the HAL is slow. SIGTERM before SIGKILL.
3. **Stuck executor by progress, and C10 (T11, K2).** Heartbeat per bus
   burst; leave loops on `BusJam`/`Mux`. Interim: `executor_stuck_after` 10 s.
4. **HAL call deadlines (T18, T20, K3).** `ACTUATE` and `TEMPERATURES` 10 s,
   `MEASURE` 60 s; pass the deadline to the executor and do not start a
   mutating job after it (C4). Changes docs/RPC.md §3.
5. **Debounce the pause (T25, K4).** Three failed polls, or an immediate
   pause only for a refused connection. A paused run should also suspend
   handler deadlines.
6. **Periodic scans must not demote a Ready reactor on one probe (T16, K5).**
7. **Stale-reading trips do not count towards the latch (T8, K6).** Changes
   docs/SAFETY.md §3.5; needs the user's sign-off.
8. **`STALL` and deadline confirmation step (T26, K9).** Small.
9. **Compute budget on CPU time (T24).** Small.
10. **`restart_reactor` grace 45 s (T32, K8).** One line.

Leave alone: watchdog timing, `boot_wait`, heater/UV TTL, lease times,
`max_pump_run`, safety tick, interlock intervals, jam back-off, power-cycle
timing, flush and checkpoint intervals, ready timeouts, respawn back-off,
clock-trust polling. They are either dictated by the hardware or fail
cheaply.

A general rule that would have prevented most of §2.3–2.5: **a timeout may
make things safe, and may report; it may not, on its own, put a component
into a state that needs a person.** Terminal states need either a second,
independent observation (a progress check) or a retry path.

---

## 5. Test timing

### 5.1 What is brittle

| Test | Problem | Evidence |
|---|---|---|
| `chibio-hal-core/tests/leases_envelope.rs` `stir_spinup_follows_legacy_sequence` | (a) After `eventually(!spinning_up)` it reads the call log at once (line 404). `spinning_up` is cleared by the safety thread; the final write is done later by the executor. That is a race, not a duration. (b) `kick < 1700 ms` (line 406) and `elapsed < 3000 ms` (line 388) are wall-clock windows of 200 ms and 750 ms around values that are quantised by a 20 ms tick plus scheduling. | Run: 2 of 12 parallel runs under load failed at line 404 with `[1.0, 0.5]` instead of `[1.0, 0.5, 0.5]`; 1 of 6 sequential |
| all of `chibio-hal-core/tests/{leases_envelope,interlock_spectrum,jam_escalation,faults_scan,unconfirmed_off}.rs` | `rig()` runs the core on `SystemClock` with production thresholds scaled down: `executor_stuck_after` 600 ms, `bus_fault_after` 300 ms, `ir_stale_after` 400 ms, watchdog 10/30 ms (`tests/common/mod.rs:396-415`). A scheduler stall of 0.4–0.6 s in any test makes an executor "stuck" or a reading "stale" and changes the scenario. 27 fixed `sleep(ms(..))` calls are followed by assertions; `eventually` budgets are ≤ 800 ms in 14 places. | read |
| `jam_escalation.rs:100`, `faults_scan.rs:423` | "last watchdog toggle less than 100 ms ago" with a 40 ms period | read |
| `faults_scan.rs:350` | 20 reads on M1 must finish in 300 ms while M0 is slow | read |
| `faults_scan.rs:412-417` | "exactly two probes within 1.1 s" (back-off 0.3 s, 0.6 s): one late or early probe fails it | read |
| `chibio-supervisor/tests/full_stack.rs` | Real processes on real time with `--ping-interval 1 --max-poll-failures 5`: five slow `status` answers in a row and the supervisor kills a reactor, after which "reactor processes survive a HAL restart" (pid comparison) fails. Direct `.unwrap()` on calls with the 2 s `FAST` deadline (`configure`, `start`, `health`, `current_experiment`) and `assert!(running(..))` without waiting right after the adoption. | read; reported flaky today |
| `chibio-rpc/tests/latency.rs:104` | median latency < 20 ms | read |
| `chibio-rpc/tests/transport.rs:114,120,159,187,312` | upper bounds of 0.5–1.5 s on calls that are meant to time out or return early | read |
| `chibio-control/src/runtime/tests/failures.rs:216` | "failed within 2.5 s" on the system clock | read |
| `chibio-sim/tests/sim.rs:350`, `chibio-clock` tests | real-time upper bounds of 5–20 s: loose enough | read |

The virtual-clock tests (`sim_virtual.rs`, most of `chibio-control`) are not
on this list. Their only real-time element is the 30 s quiesce timeout of
`VirtualClock`, which panics if a participant does not block in time; under
extreme load that could fire, but it has a wide margin.

### 5.2 How to make them robust

1. **Move the HAL-core scenario tests to the virtual clock.** `HalCore` and
   `MockBackend` already take a `Clock`, and `sim_virtual.rs` shows the
   pattern. With virtual time the tests can use the *production* thresholds
   (5 s stuck, 6 s stale, 1.5 s kick), assert exact times from the mock's
   call log, and run in milliseconds. This removes the scaled-down thresholds,
   the fixed sleeps and the `eventually` budgets in one step, and it also
   makes the "nothing else happened for 800 ms" assertions exact. Calls made
   from the test thread need a `Hold` or `advance` discipline, as the
   concurrency review notes for RPC threads.
2. **Assert order, not duration,** wherever the real clock stays. For the
   spin-up: wait until the log holds three `SetOutput(Stir, _)` entries, then
   assert the levels `[1.0, 0.5, 0.5]` and only lower bounds on the gaps
   (`kick ≥ 1.5 s`, `step ≥ 0.75 s`). A lower bound cannot fail because the
   machine is slow; the upper bound is what the virtual-clock variant checks.
3. **Wait for the effect, not for the flag.** Line 404 should poll the log
   (the effect), not `spinning_up` (the bookkeeping that precedes it). The
   same pattern is worth checking in the other tests that read `r.w()` right
   after an `eventually` on `info()`.
4. **Make `eventually` budgets generous.** They cost time only when a test
   fails. 10 s everywhere, or one constant scaled by an environment variable
   (`CHIBIO_TEST_TIME_SCALE`) for loaded CI.
5. **Negative assertions on real time ("no power cycle within 800 ms")** are
   inherently timing-dependent in the other direction (they pass vacuously on
   a slow machine). Keep them only on the virtual clock.
6. **`full_stack.rs`:** start the supervisor with the default
   `--ping-interval`/`--max-poll-failures` (or 2 s and 15) so that load cannot
   kill a child; wrap every RPC in `wait_for` or use a client with a 10–20 s
   deadline; replace the immediate `assert!(running(..))` after adoption by a
   `wait_for`. Run it apart from the parallel suite (its own `cargo test`
   invocation, or `--test-threads=1` for that binary), since it starts five
   processes and compiles nothing itself.
7. **`latency.rs`:** it is a benchmark. Mark it `#[ignore]` and run it on
   request (RPC.md §10 already documents the manual invocation); do not gate
   the suite on a 20 ms median.
8. **`transport.rs`:** assert against the configured deadline with a wide
   factor (e.g. "returned before 5 × deadline") or assert the error kind only.
