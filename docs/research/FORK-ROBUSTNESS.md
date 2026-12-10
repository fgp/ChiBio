# Research: forks that tried to make the legacy software survive a failing reactor

Status: research note, 2026-12-08. Input to the fault model of docs/hal.md, "Faults and recovery" and the I2C/mux drivers.

Method: GitHub REST API and `gh` (read-only) for all 34 forks of `HarrisonSteel/ChiBio` (and the four
forks-of-forks), `compare/master...<owner>:master` for each, a blob-less local clone of the one promising
fork, grep of patches for `os._exit`, `P8_15`, `Multiplexer`, `present`, `retry`, plus upstream
issues/PRs/branches. Downloaded code was only read, never executed.

## 1. Summary

* **One fork did what the user remembers: `colabbear/ChiBio`** (2024-09, 21 commits ahead of upstream).
  It replaces the `os._exit(4)` after 20 failed multiplexer attempts by an extra hard mux reset plus a
  **blocking wait of up to 1 h** on the failing reactor's thread, with Discord notifications, a per-reactor
  UI "retry" button and automatic retry. It does **not** quarantine the reactor, does not touch the
  device-level `os._exit` paths, and does not isolate a jammed bus.
* The **bus reset itself (P8_15) is not from a fork.** It is upstream's own code (HarrisonSteel, commit
  `40491b2`, 2021-06-15, branches `MultiplexerRobustness` / `MultiplexerDataRobustness`; also in our
  `master`). The upstream maintainer describes the intended next step (reset the mux, then stop selecting the
  offending reactor for the rest of the experiment) in upstream issue #16 but never implemented it. That is
  exactly our section 5.2.4 "quarantine" row; no public fork implements it.
* No other fork touches failure handling (section 5). There is no public evidence on whether colabbear's
  change works in the field.

## 2. Upstream baseline (our `master`, `app.py` `I2CCom`)

Single global `lock`; every call: select mux channel, verify by reading the mux back (`readRaw8`), do the
transfer, deselect.

| Stage | Behaviour |
|---|---|
| Mux select | up to 20 attempts, 20 ms sleep between; "didn't switch" (read-back mismatch) and exceptions both count |
| `tries>2` | write `0x00` to the mux (deselect all) |
| `tries` == 5, 10, 15 | `toggleWatchdog()`, then P8_15 LOW 100 ms, HIGH 100 ms (hard reset; Control Board V1.2+ only) |
| `tries>20` | `sysItems['Watchdog']['ON']=0; os._exit(4)` |
| Device transfer | up to 10 retries (20 ms), then `os._exit(4)`. `ThermometerInternal` is special: 3 failures set `present=0` (the only soft path, used by scan). `AS7341` returns -1 after the first failure |
| Absent device (`present==0`) | `os._exit(4)` ("bug in software") |
| `setPWM` read-back mismatch | recursive retry, `os._exit(4)` after more than 10 |

History: the P8_15 reset appeared in `40491b2` ("Update app.py", 2021-06-15; merged through upstream PRs
#9/#10). The 20-try loop and `os._exit` exist since the initial upload (2019). The moisture case reported by
users persisted after the reset was added: the reset happens only inside one call, and the final reaction is
still process exit.

## 3. `colabbear/ChiBio` (the relevant fork)

* Repo: https://github.com/colabbear/ChiBio (default `master`; also branch `temp`). 2 stars.
* Relevant commits (2024-09-11 push; messages carry the original dates 20240821 / 20240827):
  * `ba7d94c` "Feat: Add feature to pause when the error occurs", the core change:
    https://github.com/colabbear/ChiBio/commit/ba7d94c8caf26fa170f643315bfe1b1c7e2c64a4 . Message: "Add
    feature to pause until multiplexer connection is revived when a 'Failed to recover multiplexer on
    device' error happens." This is the error text of upstream issue #16 (opened 2024-05-31).
  * `53544f8` "Fix: Fix potential bug" (runExperiment sleeping while a reconnect succeeds; removes an early
    `return` in the cycle-wait `except`):
    https://github.com/colabbear/ChiBio/commit/53544f8333a8e1ea13aa388a77163c91ab7ca6f4
  * Same series: Discord webhook (`send_message`), cycle-time and early-stop buttons, pulsed pumps; later
    `73cd78e` (2025-04) OEM pump support. Base: upstream `4d1773d` (2024-02).
* Diff: https://github.com/HarrisonSteel/ChiBio/compare/master...colabbear:master

### 3.1 Detection

Identical to upstream: 20 failed mux select/verify attempts inside one `I2CCom` call. Nothing new for
device-level failures: the ">10 retries", absent-device and PWM read-back paths still call
`send_message("Chi.Bio Operating System Shutdown")` and `os._exit(4)`.

### 3.2 Recovery (new branch at `tries>20`)

1. `toggleWatchdog()`; P8_15 LOW 0.1 s, HIGH 0.1 s (one more hard reset on top of those at tries 5/10/15).
2. `addTerminal(M, "The device sleep due to error ...")` and a Discord message.
3. `lock.release()`, so other reactors can use the bus meanwhile.
4. `with condition[M]:` set `sysData[M]['threading']['wait']['ON']=1`, `['retry']['ON']=1` and
   `sysData[Mb]['retryDevices'][M]=1` for every present reactor Mb; then
   `condition[M].wait(3600 * wait_ON)`: sleep **up to 3600 s** on that reactor's own `threading.Condition`.
5. Woken by timeout, or by `POST /RetryConnectingMultiplexer/<M>` (UI button calling `notify_all`), it sets
   `wait.ON=0`, re-acquires the lock, resets `tries=0` and re-enters the normal 20-try select loop
   (including the resets at 5/10/15). If that fails again it sleeps again.
6. After the loop, if `retry.ON==1`: clear the flags and log/notify "succeed in connecting".

### 3.3 Marking, skipping, re-admission, watchdog

* Marking: `retryDevices[M]` (broadcast into every present reactor's dict for the UI) and
  `threading.retry.ON`. The JS disables the reactor's selector button
  (`presentDevices.Mx==0 || retryDevices.Mx==1`) and enables a per-reactor "retry" button.
* Skipping: there is no skip list. The failing reactor's own thread is parked inside `I2CCom` (its
  experiment loop stalls and misses cycles); other threads continue because the lock was released.
  `present` is never cleared.
* Re-admission: timeout (1 h) or manual button, always by re-trying the same mux select for the same
  channel. No backoff schedule, no health probe beyond the normal 20 tries.
* Watchdog: the `Watchdog['ON']=0` line is commented out in this path, so the hardware watchdog keeps being
  fed; one extra `toggleWatchdog()` per reset.
* `53544f8` makes `runExperiment` tolerate the wait flag being reset by the recovery path.

### 3.4 Did it work?

No public evidence either way: no issues or PRs on the fork, no upstream comment, never proposed
upstream. A bug-fix commit followed within minutes of the feature (same push), suggesting it was written
reactively. The reporter on upstream #16 did not adopt it (planned o-rings instead).

### 3.5 Weaknesses (from reading the code)

1. Covers only the mux-level failure. All device-level `os._exit(4)` paths remain.
2. A pause, not isolation. A jammed bus (reactor holding SDA/SCL low once its channel is selected) makes
   every reactor's mux select fail; each parks up to 1 h. Resets free the bus, but the next call for the bad
   reactor selects it again and re-jams.
3. Re-admission retries the bad channel blindly; there is no "never select this slot again".
4. A long blocking wait inside the function every hardware call goes through, with lock juggling
   (`release`, then `acquire` inside the `with condition`): deadlock and lock-leak prone (cf.
   docs/legacy-architecture.md section 6.1). `wait()` has no predicate loop (spurious wakeups).
5. No safe state while waiting: heater, stirrer and pumps keep their last settings, no TTL. A reactor stalled
   for an hour with its heater on is a safety problem (upstream has the same flaw).
6. The stalled reactor's data has a silent gap; no marker in the CSV.
7. A Discord webhook call (timeout 5 s) is made inside the I2C path, with a hard-coded external dependency.
8. No sign of hardware testing or timing data.

## 4. Upstream statements (design intent)

* Issue #16, https://github.com/HarrisonSteel/ChiBio/issues/16 (2024-05-31, still open, 2 comments).
  Reporter: with several reactors running, one reactor (a different one each time) triggers "Failed to recover
  multiplexer on device"; after 20 tries within a couple of seconds the whole app crashes and restarts; after
  restarting the offending reactor works fine. They ask for a way to "revive" the connection or drop one
  reactor while the others continue.
* Maintainer reply: the fault is upstream of the reactors (if you cannot disconnect the multiplexer from the
  offending reactor you cannot connect to a working one). Newer boards (Labmaker, last couple of years) have a
  hardware reset chip; one could cycle the multiplexer and then, for the rest of the experiment, not try to
  re-connect to the offending device, though "this is a bit dodgy". Root cause: at least 80 % of the time the
  top liquid-level sensing ring, trigger-happy under humidity or imperfectly sealed lids. Hardware fix:
  disconnect the top ring's wires; use rubber o-rings on lids.
* This validates the quarantine design in docs/hal.md, "Jammed slot" (reset via P8_15, then stop selecting the
  offending slot) and shows the fault is environmental and transient (works again after restart).

## 5. Other forks and branches examined (nothing relevant)

None changes `I2CCom` exit/recovery logic: `Janmorlock` (13 ahead: auto OD calibration, PID, population
estimation), `FedorecLab` (linting, merges), `ljm176` (ALE/zigzag), `microbial-pangenomes-lab` (replaces
`print` with a logger in the mux messages only), `zoltuz` (pump timing accuracy), `nadanai263` (custom
programs, `ChiSim.py` simulator, copy of the original app), `JackATDalton` (R plots, UV app), `said3427`
(slider limits), `harmsm`, `labmaite-gmbh` (formatting), `cxen` (PR #19, already in our master). Forks with no
commits of their own: `hs280`, `dr3y`, `sclamons`, `wilsonjholmes`, `Green2013tea`, `JohnHA106`, `lynchaos`,
`BillKinder`, `cyanocapture/*`, `HaxbyH`, `alje-lab` and the 2019-2021 stubs (not individually compared where
the push date predates 2021-06).

Upstream branches: `MultiplexerRobustness`, `MultiplexerDataRobustness` (merged: the P8_15 reset),
`add-license-1`. Upstream PRs #6, #7, #14 are unrelated robustness fixes (OD dither domain errors, timing
thread crash, division by zero); #13 (web UI freeze, fixed by using USB instead of Ethernet) and #18
(browser disconnects) are not I2C related.

Not covered: private forks and forks deeper than one level beyond the four that report a fork count
(Janmorlock, FedorecLab, ljm176, zoltuz; none examined showed fault-handling changes).

## 6. Recommendations for the HAL fault model and drivers

1. **Keep the section 5.2.4 quarantine design**; it is the piece missing from every legacy variant. The
   fork's pause confirms the need, but its re-admission retries the bad slot blindly. Make the backed-off
   probe the only place a quarantined slot is ever selected, and follow every failed probe immediately with a
   P8_15 reset.
2. **Distinguish jam from NAK.** Legacy treats both as "tries". Classify a transfer timeout/`EBUSY` right
   after a select as a jam (quarantine at once, no 20x retry) and a NAK on one device as a transient (retry 3x
   per 5.2.4). Failing fast shortens the window in which every reactor stalls (legacy: about 20 x 20 ms plus
   several 200 ms resets, seconds). A timeout alone does not prove a jam: an unpowered multiplexer or a
   crashed kernel driver looks the same (docs/hal.md sections 1.2 and 7.6).
3. **Never block a caller for an hour or hold the bus lock while recovering.** Perform the reset inside the
   bus actor, return `Faulted` to the calling reactor and let its control loop go to a safe state. Fault state
   is data (per-slot state machine plus `boot_epoch`), not a sleeping thread with flags.
4. **Drive the reactor to a safe state on quarantine:** one best-effort all-off while the slot may still be
   reachable, plus short TTLs on heater/stirrer/pump leases so the reactor is safe even if it cannot be
   reached afterwards (the fork leaves actuators running during the stall).
5. **Operator visibility and manual re-admit:** per-slot health, reason (`bus jam`, `thermometer lost`...),
   quarantine time, and a "re-probe now" command (the fork's retry button was a good idea). Notifications
   (the fork's Discord) belong outside the bus path with short timeouts.
6. **Record the gap:** write a fault/resume marker into the reactor's data record.
7. **Global `BusFault` only when the bus stays unrecoverable after reset with no slot selected** for T,
   as already planned. The maintainer's report that the reactor works again after restart supports
   backed-off re-probing instead of permanent exclusion.
8. **Fault-injection tests:** jam on one slot while the others stream; jam persisting after reset; slot
   recovering after N probes; two jammed slots; mux unresponsive with nothing selected. The simulated bus
   should model "select X: all transfers time out until mux reset".
9. **Hardware dependency:** the P8_15 reset only exists on Control Board V1.2+ / recent Labmaker units. The
   driver must be configured with, or detect, its presence; without it a jam cannot be cleared and the
   honest response is `BusFault`. Even with it, the reset works only while the multiplexer has power and the
   kernel driver is alive (docs/hal.md section 1.2). Record the board revision in device config.
10. **Document the operational mitigation** (o-rings, disconnect the top level ring, lower humidity): per
    upstream it removes most triggers.
