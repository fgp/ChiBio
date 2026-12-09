# Chi.Bio OS — Safety specification (WP 1.2)

What the HAL enforces to protect the hardware and the cultures, and how it
handles faults. Implemented once in `chibio-hal-core` (shared by the real HAL
and the simulator); the types are in `chibio_api::{hal, safety, backend}`.
Plan references: REFACTORING.md §5.2.3, §5.2.3a, §5.2.4–§5.2.6, §5.5.

**The rule of thumb:** every number here comes from the legacy software
(`app.py` on `master`) or from the plan. Anything not covered: do what the
legacy code does, or ask the user.

---

## 1. Safety profiles

`SafetyConfig` (the `[safety]` table of `hal.toml`) has two profiles. **The
default everywhere is `test`.** Only the production configuration installed
at cutover (WP 6.2) selects `production`.

| Field | `production` | `test` | Hard limit (validate) |
|---|---|---|---|
| `min_setpoint_c` | 0 | 0 | ≥ 0 |
| `max_setpoint_c` (cap) | 50 | **35** | ≤ 50; test ≤ 35 |
| `heater_cutoff_c` | 52 | **36** | > cap, ≤ cap + 2, ≤ 52; test ≤ 36 |
| `cutoff_clear_margin_c` | 2 | 2 | > 0 |
| `interlock_read_interval` | 2 s | 2 s | ≤ 2 s |
| `overtemp_reads` | 3 | 3 | ≥ 1 |
| `max_heater_duty` | 1.0 | 1.0 | (0, 1] |
| `max_stir` | 1.0 | 1.0 | (0, 1] |
| `max_pump_run` | 300 s | 300 s | ≤ 300 s |
| `max_pulse` | 3600 s | 3600 s | ≤ 86 400 s |
| `max_heat_ttl` | 120 s | **30 s** | ≤ 120 s; test ≤ 30 s |
| `max_uv_ttl` | 120 s | 120 s | ≤ 120 s |
| `default_lease` / `min_lease` / `max_lease` | 30 / 1 / 120 s | same | ≤ 120 s |
| `powercycle_off_s` | 3 s | 3 s | (0, 30 s] |

* A config file may set only some fields; the others come from the chosen
  profile. A configuration can only tighten the hard limits;
  deserialisation validates and **the HAL refuses to start** with an invalid
  configuration.
* The HAL logs the active profile at start-up and reports the full config in
  `HalHealth::safety`. **Heating tests must check
  `health().safety.profile == Test` and refuse to run otherwise** (CLAUDE.md).
* Exercising setpoints above 35 °C on real hardware needs the user present
  and their explicit go-ahead.

---

## 2. Leases and TTLs (§5.2.3)

| Rule | Value |
|---|---|
| Lease duration | `[min_lease, max_lease]` = 1–120 s; recommended 30 s; clients renew at duration / 3 |
| Lease scope | a set of `Resource`s (13 outputs + PUMP1–4) for one holder |
| Conflict | `acquire` fails with `LeaseConflict {resource, holder}` if any resource is held by another live lease; nothing is granted |
| Expiry / release / force-release | the lease's resources go to their safe value **immediately**: outputs → 0 (stirrer spin-up cancelled), running pumps stopped |
| HAL restart | all leases are gone; old ids fail with `LeaseExpired` (ids start from a random value per HAL process) |
| Device Faulted | its leases are dropped (→ `LeaseExpired` later) |
| Device Absent | operations fail `Absent`, including `renew`; leases then expire normally |
| `HEAT > 0` | TTL **mandatory**, ≤ `max_heat_ttl` (120 s; test 30 s) |
| `UV > 0` | TTL **mandatory**, ≤ `max_uv_ttl` (120 s) |
| LEDs, `LASER650`, `STIR` | TTL optional, uncapped |
| TTL expiry | that output → 0; the lease stays |
| Re-setting an output | replaces its TTL; level 0 clears it |
| Pumps | only `run_pump(pump, dir, duration ≤ 300 s)`; the HAL stops the pump when the duration ends; `duration = 0` stops it; `stop_pumps` stops all pumps of the lease |
| Pulses | `pulse(output, level, duration)` for `LEDA`..`LEDI`, `UV`, `LASER650` only (not `STIR`, `HEAT`): level in (0, 1], `0 < duration ≤ max_pulse` (3600 s; hard limit 86 400 s). The HAL switches the output on and, at the deadline, off again, on the same precise timer as pump stops. **Not subject to `max_uv_ttl`**: the deadline is its bound (also for `UV`); losing the lease still switches it off at once. If an off cannot be confirmed (jam, unreachable slot) the grace before the controlled power cycle (§6.5) is the pulse's remaining time, **capped at `max_uv_ttl`** for `UV` (pump runs are capped at `max_pump_run`). A later `set_outputs` or `pulse` of the same output replaces it (level 0 stops it) |

**Worst case when a client dies:** the heater is on for at most its TTL
(≤ 120 s, test ≤ 30 s); pumps run for at most their remaining duration
(≤ 300 s); a pulse for at most its remaining duration, but it goes off at
lease expiry if that comes first (≤ 120 s, typically 30 s); everything else
goes off at lease expiry too.

**Timing of pump stops and spin-up steps.** A pump run is timed from the
moment the HAL finished the write that switched the pump on; a stirrer
spin-up step from the write of the previous step (the first from the kick
write), as in the legacy code. The safety thread does not poll for these:
it sleeps until the earliest pump end or spin-up step (a new run or spin-up
wakes it; pulse ends count like pump ends) and queues the stop / next step as a safety pass at the **front**
of the slot's executor queue. Normally the pump is therefore off a few
milliseconds after its deadline (one executor wake-up plus the bus write).
A long measurement does not delay it by a whole job: spectrum jobs run
queued safety passes **between their backend calls** (shots). The worst
case is thus the remainder of the *one* backend call in progress, i.e. one
spectrum shot ((steps + 1) x 2.78 ms + about 0.2 s; about 0.9 s at 255
steps, typically 0.2 to 0.4 s), plus a retry of that shot (AS7341 failed
once) in the worst case. A shot cannot be interrupted: the backend sleeps
for the integration outside the bus lock, but the trait gives the HAL no
hook to run a write during that wait.

**Completion events.** A pump run or pulse that was started with a tag
ends with a recorded `ActionCompletion` (RPC.md §3a, EVENTS.md §5). It is
recorded when the stop has actually been applied, i.e. after the write that
switched the pump / output off returned (for `Replaced` / `Stopped`: after
the write of the new value or of 0), so `ran` is the true on-time (start
write done to stop write done) and shows any lateness. Where the HAL drops
its bookkeeping without a separate write (device fault, `Absent`, watchdog
pause, re-initialisation, or the all-off paths), the completion (reason
`fault`) is recorded when that all-off job has finished or at the moment of
the fault, as nothing more can be done for it.

**Backstop.** The safety thread also ticks every `safety_tick` (250 ms):
lease expiry, TTLs (heater, UV, LEDs), the stale-IR rule and interlock reads
are enforced with <= 250 ms + the executor latency above, and the tick
repeats the pump / spin-up deadline check, so those cannot be missed even if
a wake-up were lost. Safe-off operations are queued **at the front** of the
slot's executor queue; only the queued *safety passes* (pump stops, spin-up
steps, safe values of dirty resources) run inside a measurement, other front
jobs (all-off, emergency off) wait for the end of the running job.

---

## 3. Thermal interlock (§5.2.3a)

Per reactor, in the HAL, independent of any script or lease.

### 3.1 Setpoint cap (variable store)
The HAL has no setpoints. The variable store of the reactor process clamps
the declared `min`/`max` of every variable with
`role = "temperature_setpoint"` into `[min_setpoint_c, max_setpoint_c]`
(read from `HalHealth::safety` at start-up and whenever the HAL reconnects)
and rejects writes outside it, from scripts and from the API alike
(`OutOfRange`). If the HAL's safety config cannot be read, the store uses the
**test** profile values.

### 3.2 Monitoring
While a reactor's `HEAT` level is > 0 (including during its TTL):
* the safety thread queues an IR read on the reactor's executor whenever the
  last IR read attempt is ≥ `interlock_read_interval` (2 s) old. Reads made
  for `read_temperatures` count too. These reads serve the over-temperature
  check only.
* Every IR read attempt is classified:

| Result | Classification |
|---|---|
| backend error, non-finite value | failed read |
| raw value > 100 °C (`legacy::IR_GLITCH_ABOVE_C`) | glitch → failed read (the legacy filter) |
| otherwise | good read |

The HAL does **not** judge missing, stale or implausible readings. The heater
PWM is generated in hardware (PCA9685): a duty that was safe a minute ago
stays safe, and the TTL still ends it. Sensor failures (no reading, jumps,
out-of-range values) are handled by the thermostat script, which sets
`HEAT = 0` itself. Without a usable IR reading it flies blind with
the integral term only (no P, no MPC feed-forward), which decays by 0.02 per
30 s run: the duty reaches 0 within 50 runs (25 min) at the latest, with or
without pumping, and stays 0 until a usable reading returns. Nothing else
bounds a missing IR reading: the script stays healthy, so the lease and the
heater TTL keep being renewed.

### 3.3 Trip
There is one trip. The HAL counts consecutive **good** reads above
`heater_cutoff_c`; a good read at or below the cut-off resets the count;
failed and glitch reads neither count nor reset. When, while `HEAT > 0`, the
count reaches `overtemp_reads` (3), the HAL switches `HEAT` to 0 at once
(front of the queue) and **locks** the heater:
`OverTemperature {ir_c, cutoff_c}`. Three in a row guards against a single
fluke reading switching the heater off.

The pre-heat check in `set_outputs(HEAT > 0)` applies the same rule: if the
last `overtemp_reads` good reads (the latest younger than 30 s) were above
the cut-off, the call trips and fails.

A trip is recorded in the HAL log and reported in `ReactorInfo::heater_lock`;
reactor processes see it there and write a `heater_locked` event record.

### 3.4 While locked
* `set_outputs` with `HEAT > 0` fails with `HeaterLocked {reason}`
  and applies nothing of that call. `HEAT = 0` always succeeds.
* The HAL keeps reading the IR temperature every 2 s while locked (to
  evaluate the clearing condition), for at most 10 min after the trip, and
  afterwards only on `read_temperatures`.

### 3.5 Clearing
* The lock clears once a good read is < `heater_cutoff_c −
  cutoff_clear_margin_c` (34 °C in test, 50 °C in production), read after the
  trip.
* There is no latch: however often it trips, the lock clears this way.
* `HalAdmin::reset_heater_lock` (a user action via `ControlService`, web,
  `chibioctl`) is rarely needed. It takes a fresh read and clears the lock
  early if the clearing condition holds; otherwise it fails with
  `HeaterLocked` and changes nothing. Without a lock it does nothing.
* A HAL restart forgets locks (the HAL is restarted rarely and deliberately;
  the TTL still applies).

### 3.6 Duty cap
`set_outputs(HEAT, x)` with `x > max_heater_duty` fails with
`InvalidArgument` (not clamped).

---

## 4. Actuator envelope (§5.2.3a)

Values from the legacy software. Out-of-range values are **rejected** with
`InvalidArgument`, never clamped. Non-finite values (NaN, ±∞) are always
rejected.

| Output | Rule | Legacy source |
|---|---|---|
| All PWM outputs (LEDA–I, UV, STIR, HEAT) | level ∈ [0, 1]; register `OFF = int(level × 4095.99)`, `ON = 0`; read-back verified | `setPWM` |
| PWM frequencies | reactor PCA9685 (`0x60`) prescale **`0x03`** (≈ 1526 Hz); pump board (`0x61`) prescale **`0x1e`** (≈ 200 Hz). Constants in the driver, not configurable | `initialise` |
| PCA9685 set-up | MODE1 `0x10` (sleep, all-call off) → `0x04 = 0xe6` (SUBADR3 off `0x74`) → prescale → MODE1 `0x00` (wake) | `setPWM` start-up |
| `HEAT` | ≤ `max_heater_duty`; TTL mandatory; interlock (§3) | |
| `UV` | level ∈ [0, 1]; TTL mandatory | |
| `STIR` | ≤ `max_stir` (1.0); spin-up below; tests use **0.5** | `SetOutput('Stir')` |
| `LASER650` | DAC (`0x48`) code = `int(level × 0.303 × 4095.9)`; `sf = 0.303` cannot be bypassed | `SetOutput('LASER650')` |
| Pumps | H-bridge full on/off only: forward = In1 1 / In2 0, reverse = In1 0 / In2 1, off = 0 / 0; run ≤ 300 s per call; rate ∈ [−1, 1] is a slow-PWM concept above the HAL | `PumpModulation` |
| Illumination in measurements | LEDs and laser only, level ∈ [0, 1] | `GetTransmission` |

**Stirrer spin-up** (`safety::stir_spinup`): when `STIR` goes from 0 (or
from "unknown" after an initialisation) to `t > 0`: 1.0 for 1.5 s; then 0.5
for 0.75 s if `t > 0.4`; then 0.7 for 0.75 s if `t > 0.8`; then `t`.
* `set_outputs` returns after the first step; the safety thread applies the
  later steps (non-blocking for the executor).
* A new `STIR` level during spin-up replaces the final target; 0 stops at
  once; a lease expiry or TTL cancels the sequence (→ 0).
* Changing the level of a running stirrer is applied directly (no spin-up).
  This deliberately differs from the legacy code, which re-ran the spin-up on
  every change.
* The legacy LEDV mixing (LEDB/LEDI, `ScaleFactor` 0.4, saturation at 1.0) is
  done above the HAL (docs/SCRIPTING.md).

**Changing any envelope value** means changing HAL code or the safety config,
with a review. Scripts and APIs can never change them.

---

## 5. Atomic measurements

`measure_spectrum` (and the LED-version detection inside `init`) run as one
executor operation:
1. remember the current level of every output to be changed;
2. apply the illumination; with `exclusive_optics`, set every other optical
   output (LEDs, UV, laser) to 0 — including outputs held by other leases;
3. take the shots (≤ 6 bands each, in request order);
4. restore every changed output to its remembered level — **also on
   failure** — unless a lease expiry/TTL changed the "desired" level
   meanwhile (then the new desired level is applied);
5. a TTL that expires during the measurement is honoured at step 4.

Temperatures and spectra need no lease. Per shot, the backend retries once
with a chip power-cycle (legacy `GetLight`); after that the call fails with
`Bus`. **No fake "unity" values** (legacy behaviour dropped).

---

## 6. Faults (§5.2.4)

### 6.1 Error classes (backend → core)

| `BackendError` | Meaning | Core reaction |
|---|---|---|
| `NoDevice` | NACK at the addressed chip | from `probe`: slot empty. Otherwise: failure |
| `Bus`, `Timeout` | transfer on this slot failed after the backend's retries (3 retries, 10/20/40 ms back-off; PWM read-back mismatch) | failure (counter +1) |
| `BusJam` | selecting this slot held SDA/SCL low; the backend deselected, reset the mux (P8_15) and verified the bus with no channel selected | **this slot** → `Faulted (bus jam)` at once, quarantined |
| `Mux` | the bus is unusable regardless of slot (mux won't switch/verify, or still jammed with no channel selected after a reset) | bus health → `Degraded`; after `bus_fault_after` (10 s) → `BusFault` |
| `InvalidArgument`, `Unsupported` | core bug | `HalError::Internal`, no failure count |

### 6.2 Reactor state machine

```
            scan: probe ok, ID ok, unique, init ok (boot_epoch+1)
  (unknown) ───────────────────────────────────────────────► Ready
                                                             │  ▲
   5 consecutive failures; internal thermometer gone;       │  │ scan or reset_fault: probe ok,
   init failed; BusJam; duplicate ID                         ▼  │ ID ok, unique, init ok (boot_epoch+1)
                                                           Faulted
   scan: probe says empty (Ready or Faulted) ───────────────► Absent ──(scan finds it)──► Ready
```

* **Entering `Faulted`:** one best-effort `all_off` (skipped for `BusJam`,
  which must not select the slot — except the emergency off of §6.5), drop
  all leases, reject every later operation except `info` with
  `HalError::Faulted {reason}`.
* **Failure counter:** consecutive failed operations of this device
  (`Bus`/`Timeout`/`NoDevice` outside a probe); any successful operation
  resets it; threshold `fault_after_failures` = 5. A failed read of the
  internal thermometer while the IR thermometer still answers →
  `InternalThermometer` fault at once.
* **Bus jam** (REFACTORING.md §5.2.4): detected by the backend right after a
  channel select (a transfer times out on that slot although the bus was
  healthy before the select). The backend resets the multiplexer (P8_15),
  confirms the bus works with no channel selected, and returns `BusJam`; if
  the bus still does not work it returns `Mux` instead (→ global).
* **Bus jam quarantine:** no traffic to the slot except re-probes after 30 s,
  then 1 min, then every 5 min (`SlotContent::Jammed {retry_in_s}`), and the
  single emergency-off burst of §6.5. A re-probe is one select plus one
  thermometer read, followed at once by a multiplexer reset if it fails. A
  successful re-probe re-runs the scan steps for that slot. Other slots
  continue unaffected. `HalAdmin::reprobe_slot` ("re-probe now") and
  `reset_fault` probe at once, ignoring the back-off.
* **Leaving `Faulted`:** only through a scan (periodic or requested) or
  `HalAdmin::reset_fault`, which probe, read the ID and re-initialise
  (`boot_epoch` + 1). The process never exits because of a reactor fault.
* **Absent:** a clean "empty" probe of the device's slot. Moving a device:
  the next scan finds its ID in a new slot → re-route, re-init, `boot_epoch`
  + 1; leases survive if not expired.
* **Duplicate ID** in two or more slots: all those slots are
  `SlotContent::Duplicate` and the device is `Faulted (DuplicateId)` until a
  scan sees the ID in one slot only.
* **Unidentified slot** (probe ok, ID unreadable): reported in `scan`/`health`,
  never routed, not usable in experiments.

### 6.3 Scan algorithm
1. For every slot (in parallel on the executors; quarantined slots skipped
   unless their re-probe is due): `probe`; if present, `read_device_id`.
2. Build the new `ID → slot` table; mark duplicates.
3. For each ID: if new, moved, or previously not Ready → `init` (on its
   executor) → Ready, `boot_epoch` + 1. If Ready in the same slot → nothing.
4. IDs no longer found → `Absent` (leases are kept until they expire).
5. Concurrent `scan` calls are coalesced.

### 6.4 Power loss and re-initialisation (§5.2.5)
A reactor's chips are initialised whenever it goes not-Ready → Ready, shows
up in a different slot, or `renew` detects a power loss (`power_lost()`:
PCA9685 MODE1/prescale at power-on defaults). Every initialisation leaves all
outputs off and bumps `boot_epoch`; clients see the new value in
`LeaseGrant::boot_epoch` / `ReactorInfo` and re-apply their desired outputs.
The HAL's own TTL/lease bookkeeping is reset for that device's outputs (they
are 0 now); leases survive.

### 6.5 Jammed reactor with the heater or UV on
The typical reactor failure (moisture on the top level ring) jams the bus.
The jammed reactor's PCA9685 keeps driving whatever it was driving: **a
heater left on there runs uncontrolled** (no IR reads, no TTL, no
interlock) and can burn out the element. Therefore, when a slot reports
`BusJam` while its HEAT or UV may be on (desired level > 0, or a write of it
pending/failed):

1. **Emergency off, once, at once.** The slot's executor calls
   `SlotBackend::emergency_off()` — one select–write–deselect burst (reactor
   PCA9685 HEAT, UV and ALL_LED to 0, no read-back, no retries) — and then
   `Backend::recover_bus()` (mux reset) whatever the outcome. This is the
   **one sanctioned exception** to "a quarantined slot is selected only by
   the back-off re-probe". If it succeeds the slot is quarantined as usual.
2. **Controlled power cycle** if the emergency off fails (or the backend
   cannot do it): once the hot output's remaining TTL has run out (≤
   `max_heat_ttl`; immediately if the TTL already expired or the state is
   unknown) — or never, if the slot recovered meanwhile — the HAL stops
   toggling the watchdog for `powercycle_off_s` (3 s; measured on the device:
   the reactors drop out ≈ 1.5–1.9 s after the last toggle), then resumes,
   waits `watchdog.boot_wait` and rescans with forced re-initialisation of
   every reactor (`boot_epoch` + 1 everywhere; reactor processes re-apply
   their outputs). `HalHealth::healthy` is false and
   `watchdog.stopped_reason` says "controlled power cycle" meanwhile.
3. **Rate limit.** After a power cycle the jammed slot is not re-probed for
   10 min. After the 2nd power cycle for the same device within 30 min the
   slot is re-admitted **only manually** (`reprobe_slot` / `reset_fault`;
   `retry_in_s = u64::MAX`). This is safe: after a power cycle its heater is
   off, and the slot is never selected again except by a probe whose success
   re-initialises it with all outputs off.

**Trade-off (decided):** a brief global pause (≈ 3 s off + 2 s boot wait +
re-init; every experiment continues after re-applying its outputs) is
preferred to an uncontrolled heater. Without a working watchdog (`enabled =
false`) no power cycle is possible: the HAL logs an error and makes the slot
manual-re-admission only.

### 6.6 Global bus fault
`BusFault` when the bus is unusable for more than `bus_fault_after` (10 s), or
an executor is stuck (busy > `executor_stuck_after` = 5 s). Then the
watchdog stops toggling (powers down every reactor), the core keeps calling
`recover_bus` at most once per second, and resumes toggling once the bus is
healthy and no executor is stuck. A per-reactor `Faulted` **never** affects
the watchdog.

**Pause.** Whenever the watchdog stops toggling (bus fault, stuck executor,
controlled power cycle), the core pauses all bus traffic: device operations
fail with `Unavailable`, safety passes and re-probes are skipped, and the
output bookkeeping is reset (the reactors lose power, so everything is off).
The pause ends after the re-initialisation scan that follows the watchdog's
resumption (`boot_wait` later). Without the pause, every healthy slot would
report a jam while the reactors are unpowered.

---

### 6.7 Dropped output bookkeeping needs a confirmed off
The core forgets a device's outputs on several paths: a scan no longer finds
the reactor (three NACKs, or an unreadable ID chip, while its PWM chip may
still drive the heater), a fault, a failed init, a duplicate ID, a watchdog
pause. Forgetting them also ends the TTL, the lease and the interlock reads,
so **bookkeeping of a hazardous output (HEAT, UV, a pump) is only dropped
together with a confirmed off**:
* a successful `init` or `all_off` of the slot, or
* the power loss of a controlled power cycle.

Otherwise the slot becomes *unconfirmed* (`State::unconfirmed_off`) and a
controlled power cycle (§6.5) is scheduled after the outputs' remaining
on-time (TTL or pump run, capped; zero for a pending safe-off write; at
least `boot_wait` + 10 s for a watchdog pause, so the re-initialisation can
confirm first). A later successful init or all-off of the slot cancels it.

Consequences:
* a running pump makes a jammed slot hazardous even if the emergency off
  succeeds, because that burst writes only the reactor's PWM chip, not the
  pump board;
* a re-probe that finds a hot jammed slot empty or unidentified keeps the
  pending power cycle.

In code, `Device::reset_outputs` and `Device::fault` return a `#[must_use]`
`Dropped` value: every call site either confirms an off, escalates, or says
which path is responsible (`Dropped::handled`).

## 7. Watchdog (§5.2.6, D9)

* **Timing (legacy, config `[watchdog]`):** P8_11 (gpio45) high 50 ms, low
  150 ms (period ≈ 200 ms), on a dedicated thread.
* **The reactors are powered only while the pin toggles** (verified on the
  device): without toggling every reactor loses power and the I2C bus jams
  (`ETIMEDOUT`/`EBUSY`). Therefore:
  * at HAL start the watchdog thread starts toggling **first**, and the core
    waits `boot_wait` (2 s, legacy) before the first scan;
  * any bus access presupposes a toggling watchdog — tests on the device run
    with the HAL (or an equivalent toggler) active and hold the hardware lock;
  * stopping the watchdog (HAL exit, `BusFault`) switches every reactor off,
    and the next initialisation bumps `boot_epoch`.
* **Gating:** it toggles only while the HAL is healthy: every executor idle or
  progressing within 5 s, and no sustained `BusFault`. `HalHealth::healthy`
  is exactly this gate.
* On a clean HAL shutdown (SIGTERM, D4): `all_off_everywhere`, then stop
  toggling, then exit.
* The sim backend ignores the pin by default (`set_watchdog_pin` records
  calls only); `SimBuilder::watchdog_powers_reactors(trip)` models the
  power dependency for tests.

---

## 8. Above the HAL

These are enforced by the reactor process (WP 2.4, 3.1) and complement the
HAL rules:
* **Liveness:** the runtime renews leases and TTLs (heater TTL, pump runs)
  only while the owning script is healthy (§5.4.6). A script that is unhealthy
  or fails 3 times in a row becomes `Failed`, its ownership is released, and
  the HAL safes its outputs.
* **Manual control** (docs/UI-BACKEND.md B8) belongs to a *manual session*
  (an id chosen by the client), not to a shared owner. A session lives only
  while it is renewed (`manual_set`, `manual_keepalive`); after
  `manual_session_ttl` (default 10 s) without renewal the reactor releases
  everything it holds (`manual_released {by: "expired"}`): the values reset
  to their safe defaults and the adapters stop renewing the HAL leases and
  TTLs, exactly as for any release. The adapters do not depend on that
  expiry: for them a manual owner is healthy only until its session's own
  deadline (the session table is shared with them), so at the deadline the
  HAL lease, the heater/UV TTL refresh and the pump repeats stop whatever
  the maintenance thread does. A crashed browser or `chibioctl` therefore
  leaves an output on for at most the session TTL (10 s) plus the HAL's
  remaining lease or TTL (a pump: its current run; the heater: its TTL, at
  most 30 s; other outputs: the lease, 30 s after the last renewal). The
  maintenance thread only does the bookkeeping (release in the store,
  `manual_released`); if it is late (a slow HAL or supervisor call) the
  release is late, the outputs are not kept alive. A panic of the
  maintenance or adapter thread aborts the reactor process (the supervisor
  restarts it), as a panic in a HAL thread does. Manual sessions
  are not persisted: a reactor restart ends them. A script that takes a
  resource over ends the session's hold on it. No interlock, cap or TTL of
  the HAL changed.
* **Recommended client timing:** lease 30 s renewed every 10 s; heater TTL =
  `min(max_heat_ttl, 30 s)` renewed every TTL / 3; pump slow PWM per
  docs/SCRIPTING.md.
* **Setpoint cap:** §3.1.

---

## 9. Clock trust and provisional data (§5.5)

Operations never wait for the clock. While the supervisor's trust state is
`Unconfirmed`, resumed runs assume a zero gap, scripts get
`ev.dt_reliable = false` on the first run after the resume, and records are
written with `t_tentative = true`. On confirmation (NTP or user), a
`clock_confirmed {gap_s}` record is appended; timestamps are never
rewritten. Details: docs/STATE.md §6.

---

## 10. Tests required (WP 2.2 Done criteria)

Every row of §2, §3, §4 and §6 has a test on `FakeBus` and on the simulator:
lease conflict/expiry/release safing, each TTL, pump stop timers,
over-temperature (three in a row), no trip on missing or implausible reads,
the IR glitch filter, lock/unlock rules, no latch, admin reset, the spin-up sequence and
its cancellation, out-of-range/NaN rejection, illumination restore on
success and failure, failure counting → Faulted, bus-jam quarantine and
back-off, duplicate and unidentified IDs, slot moves, power-loss
re-initialisation, watchdog gating.
