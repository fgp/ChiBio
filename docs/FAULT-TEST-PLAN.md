# Chi.Bio OS — corner-case and fault-injection test plan

A design, not an implementation. Two goals (the user's): **(1)** every control
loop (std script) behaves correctly in every corner case; **(2)** the stack
tolerates faults: failed hardware communication and short process lock-ups,
on the simulator and on the real device.

Device rules (the `deploy-and-run-on-device` skill, docs/hal.md) take
precedence over everything here. §5 adds rules for fault injection on
hardware; they only tighten the existing ones.

Contents: 1 tiers · 2 script corner cases · 3 fault catalogue · 4 injection
mechanisms (incl. options for I2C faults on hardware) · 5 hardware safety rules (incl. HAL lock-ups) · 6 harness · 7 work packages ·
8 contract changes · 9 suspected weaknesses to confirm first.

---

## 1. Test tiers

| Tier | What runs | Time | Faults | Where |
|---|---|---|---|---|
| **T1** in-process | `SimBackend` + `HalCore` + adapters + `Coordinator`/`ScriptHost` on a `VirtualClock` (as `std_scripts.rs::sim`, `coordinator/tests::Rig`, `chibioctl script test`) | virtual: 48 h in seconds | every sim hook, called directly; deterministic per seed | host, `cargo test` |
| **T2** processes on the sim | real binaries (`chibio-supervisor` → `chibio-hal --backend sim`, `chibio-reactor`, `chibio-web`), as `full_stack.rs` | real time (the binaries run the sim on the system clock) | signals (STOP/CONT/KILL/TERM); sim faults over RPC (§4.1); storage and clock faults | host; also on the device with `--backend sim` (1 slow core, no lock needed) |
| **T3** device | the stack with `--backend real` on all connected reactors | real time | signals; I2C faults by `strace` syscall injection into the unmodified HAL (§4.2, the user's decision), under §5 | device |

All script-logic coverage belongs in T1 (only tier with accelerated time and
ground truth). T2 covers what needs process boundaries. T3 repeats a small,
safe subset to check that the real bus, the real retries and the hardware
watchdog behave as the simulator assumes.

---

## 2. Corner cases per std script (T1 unless noted)

Observation in every case: exports and options (`H::get` / `ReactorClient`
vars), records and events (`MemoryRecorder` / `records`), script status
(`status`, `script_error`), and the simulator's ground truth
(`SimBackend::snapshot`, `output_level`, `pump_drive`, `op_count`). "Legacy"
= `app.py` on `legacy` (line numbers of `git show legacy:app.py`).
`[new]` = not covered by an existing test; the others exist and are only
listed for completeness of the matrix.

### 2.1 thermostat (legacy `Thermostat`, L839–915)

| # | Case | Expected | Observe |
|---|---|---|---|
| TH1 | target at range edges: 0, min, cap (35 test / 50 prod), cap + 0.5, NaN [new] | write above the cap or NaN rejected `OutOfRange` by the store, old value kept; target 0 or below ambient: duty 0 for good, `thermalized` false, no error | `set` result; `heater.duty`; sim HEAT level |
| TH2 | set-point jump > 2 °C and ≤ 2 °C, up and down, repeatedly within one period [new] | > 2: integral reset to 0 on the next run (legacy L878); ≤ 2: integral kept and clamped [0, 1]; `thermalized` false until held 300 s again | `script-state thermostat` (`integral`, `last_target`); vectors already cover single jumps |
| TH3 | IR read fails / glitch (> 100 °C) for 1, 3, 51 runs, then recovers (exists) | blind: duty = integral − 0.02 per run, 0 after ≤ 50 runs; one warning at start and one at 0; normal PI on recovery | `heater.duty` trajectory; log records |
| TH4 | IR implausible but < 100: stuck value; fixed −40, 0, 60; ±1 °C noise (M0's real sensor, openissues); slow drift [new] | legacy regulates on what it reads (no plausibility filter), so does the script. Stuck below target: integral winds to 1 → full heat until the HAL interlock; **the true temperature must stay ≤ cut-off + overshoot** only if the HAL sees good reads above cut-off, which a stuck sensor never gives. Record the true-temperature trajectory: this is the main undefended thermal case (see §9 W1) | sim true temperature vs `temp.ir`; `heater_lock` |
| TH5 | external thermometer (one on the control board, for all reactors) 0 / negative / failing / reading 40 °C (openissues) while pump1 runs [new] | `temp.external ≤ 0`: MPC term 0 (legacy L858); failing: last value kept by the sampler, MPC uses it; MPC never makes duty leave [0, 1] | `heater.duty`, with `pump1.rate` 0.02 and 1.0 (chemostat) |
| TH6 | **every** sensor fails, or the HAL answers `Unavailable` / `Timeout` / `Faulted` to `read_temperatures()` [new] | **W2 resolved (user decision 2026-12-10: failed is transient).** The handler throws; the run fails (`script_error`, alert, "last run failed"), the script stays active and is invoked again at its next timer; the blind-run behaviour is the legacy one, and regulation resumes as soon as the reads return (test `th6_an_outage_of_the_whole_call_is_a_blind_run`). The heater keeps the duty of the last good run while the runs fail (TTL-renewed; the HAL interlock bounds it) | `script_error`; `heater.duty` |
| TH7 | deactivate while heating; activate while hot (IR > target); deactivate/activate faster than one period [new] | deactivation: HEAT 0 at once (owner released), `heater.duty` 0; re-activation: first run resets the integral only if `last_target` differs by > 2 (it is persisted), so a quick off/on continues with the old integral | sim HEAT level within one safety tick |
| TH8 | over-temperature trip while the script is healthy (ambient pushed up in the sim; `heater_cutoff_c` 36) [new at script level] | HAL locks the heater; the script's `heater.duty` write fails in the adapter, script stays healthy, `heater_locked` event; after the lock clears (< 34 °C) heating resumes without user action | `heater_locked` record; `ReactorInfo::heater_lock`; duty after clearing |
| TH9 | reactor restart / kill −9 / clean stop, mid-heating and during a blind phase; resume after 10 s, 10 min, 2 h, with a trusted and an unconfirmed clock [new] | integral and `last_target` restored from the checkpoint; `state.*` (faults, smoothing, hold) reset → `thermalized` false for ≥ 300 s; first run after a long gap regulates on a fresh reading (no jump from stale state); heater off during the downtime (TTL ≤ 30 s) | checkpoint (`chibioctl checkpoint`), `resume` event, HEAT ground truth during the gap |
| TH10 | manual session takes `heater` while the thermostat is active, then releases / expires [new] | defined by the ownership rules (script owns → manual `set` refused, or take-over ends the script's hold): assert whichever controlscripts.md specifies, and that after release exactly one owner drives HEAT and the script's next run re-applies its duty | `owner` of `heater`, `manual_released`, HEAT level |
| TH11 | `all-off`, experiment end, device `Faulted`/`Absent` → pause → resume [partly exists] | HEAT 0 at once; after `all-off` the script stays active and re-applies on its next run (or is deactivated: assert the documented behaviour); paused run: no handler runs, deadlines suspended | HEAT level; `device_unavailable` / `device_ready` |

### 2.2 od_calibration (replaces legacy `CalibrateOD`, L1915ff)

| # | Case | Expected | Observe |
|---|---|---|---|
| OC1 | thermostat not active / never thermalizes / fails while waiting [new] | stays `waiting_temperature` for ever, stirrer on, no measurement, no error; deactivation cancels, previous `zero`/`calibrated` kept | `status`, `message`, `op_count(ReadSpectrum)` = 0 |
| OC2 | temperature leaves the tolerance between tick and sample, and mid-window [new] | back to `waiting_temperature`, window cleared, `readings` 0 | exports |
| OC3 | option edges: `n_min` 3 / 200, `interval_s` 6 (= settle 5 + measure), `rel_tol` 1e-5 / 0.5, `stir_level` 0, `true_od` 0 / 10; options changed mid-window (n_min lowered below the current window) [new] | never settles at 1e-5 with noise (message says "too noisy"); window trimmed to the new `n_min`; interval 6: no overlap of two samples (`state.busy`) | `message`, `readings`, timing of `ReadSpectrum` |
| OC4 | measurement fails once / for ever (spectrum `Fail`), saturated (65535), stuck constant, garbage, raw 0 (laser dead) [new] | failure: logged (`log_error`), stirrer restored, retried at the next interval, script stays healthy (caught) — **but `log_error` counts as an error for `script test`**: decide whether a persistent failure should end in `Failed`; saturated/stuck: settles on a wrong zero silently unless > 100000 (legacy accepted any value incl. 0 — rewrite refuses `zero ≤ 0`); raw 0: "no light reaches the sensor", never settles | `message`, `zero`, records |
| OC5 | implausible zero (exists), `od.cal_a ≤ 0` and `cal_b ≤ 0` [new] | no solution → message, warn once, keeps measuring | `message` |
| OC6 | deactivate between `stir 0` and the sample (5 s settle) [new] | stirrer goes to its safe value (0) — released; pending `after` cancelled; re-activation starts with a clean window (`state.busy` must not stay true: `state` is reset on activation? assert) | `stir.level`, sim STIR, second activation completes |
| OC7 | restart / kill −9 mid-window and between settle and sample [new] | `persist.zero/calibrated` survive; window (`state`) is committed state → continues or restarts cleanly; a pending `after(5)` persists (restore.rs) and must not fire on a stale `busy` | completes after resume; no double sample |
| OC8 | re-calibration while `cycle` is active (both own `stir`) [new] | activation refused with an ownership conflict (assert the message), cycle undisturbed | activation result |
| OC9 | new experiment [exists partly] | starts uncalibrated; `cycle` activation refused | `calibrated` false |

### 2.3 cycle (legacy `runExperiment` L2152–2304, `RegulateOD` L1949–2062, `Zigzag` L2064–2096, `MeasureOD`, `MeasureFP`)

**Sequence**

| # | Case | Expected | Observe |
|---|---|---|---|
| CY1 | activation without calibration (exists); with `od_calibration` not in the run [new] | refused with the calibration message / the `needs` error | activation error |
| CY2 | deactivate in each phase: settling (stir off), measuring, between `measured` and pump-out end, during pump2's run, between `pumpout_done` and `pumped_out` [new] | pumps stop at once (HAL stops a released pump), stirrer to safe value; no `measured`/`pumped_out` for the aborted cycle; re-activation: `cycles` continues (legacy un-counts a cycle stopped during settling, L2165), first cycle has unknown `dt` → pump1 0 | sim `pump_drive`, events, `cycle.cycles` |
| CY3 | restart / kill −9 / pause (device Faulted) in each phase of CY2 [one exists] | cycle restarts after `cycle_ended` at the latest (lost pump2 completion); no second pump-out for the same cycle; pump1 slow-PWM not left on; gap > 3 periods or unreliable `dt` → pump1 0 for one cycle, integrators untouched, growth estimator skipped | per-cycle records; total pump2 on-time per cycle ≤ planned + 1 s (ground truth) |
| CY4 | measurement fails: OD spectrum fails once / N cycles / for ever; FP fails but OD works; temperatures fail [new] | caught: stirrer restored, pump1 0, error logged, no `measured`, next cycle on time; never `Failed`; pump2 not run for that cycle (legacy would have crashed the thread and left pumps at their last rate, fault 34) | `pump1.rate`, records, sim pumps |
| CY5 | cycle longer than the period: chemostat with a long pump-out (exists), slow bus (`set_slow`), `min_mix_s` > period [new] | next cycle delayed, not overlapped; one warning; `dt` = start-to-start | cycle start times |
| CY6 | `stir_on` false / toggled mid-cycle; `stir_level` 0, 1.0, changed mid-cycle [new] | stirrer stays off in all phases when off; a level change applies without spin-up (documented deviation); always 0 during settle + measure | sim STIR level sampled at `ReadSpectrum` |

**Measurement (legacy `MeasureOD`)**

| # | Case | Expected | Observe |
|---|---|---|---|
| CY7 | raw ≤ 0.001 (laser dead / stuck 0) [new] | OD 0 (legacy L1880: prints, OD 0) → turbidostat sees OD below target → pump1 0: safe direction | `cycle.od`, `pump1.rate` |
| CY8 | raw above the zero (blank drift) → negative OD (min ≈ −3.7) [new] | legacy: `log(target/OD)` caught → growth 0; pump1 from the integrals only, clamped ≥ 0 | vector replay with negative OD |
| CY9 | saturated (65535), garbage per reading, one outlier in 4 readings, stuck constant [new] | plain mean of 4 ODs (legacy: no outlier rejection); garbage OD jump > 0.04 → spike guard, pump1 0 that cycle (legacy L2025); stuck: constant OD, pumps steady | `cycle.od`, pump rates |
| CY10 | OD beyond the calibrated range: true OD 3–10, and `zero` far off | finite values, pump1 clamped to 0.02, pump2 = 4·p1 + 0.07; no NaN ever written to an export (store rejects NaN: would be a script error) | exports finite; no `script_error` |

**Regulation**

| # | Case | Expected | Observe |
|---|---|---|---|
| CY11 | `od_target` 0, 1e-6, 10; jump from 0.3 to 3 and back mid-run [partly: vectors] | target ≤ 0 → 1e-6 (legacy L1960); jump down: pump1 saturates at 0.02 until reached, integrals per legacy; jump up: pump1 0, integral 1 reset when error < 0.01 | replay + closed loop on the sim: OD converges, no oscillation growth |
| CY12 | first 3 cycles; `cycles % 5 == 1` flush; `pastpumping` after cycle 15 with < 10 history entries after a resume [exists as pure tests; new in closed loop after restore] | pump1 0; pump2 0.25; both pumps 0 when the 9+1 sum is exactly 0 | records |
| CY13 | mode switches mid-run in every direction (turbidostat ↔ chemostat ↔ off), also during a pump-out; invalid mode string via API [new] | takes effect at the next regulation step; `off`: pumps 0 from that step (a running pump2 run finishes: assert ≤ its planned time); integrators kept across `off` (legacy: `OD.ON` 0 just skips RegulateOD); invalid: store rejects (choices) | pump rates per cycle |
| CY14 | chemostat edges: `chemostat_p1` 0, 0.02, 1.0; `volume_ml` 1 and max; direction −1 on either pump [partly] | p1 unclamped as legacy (pump1 always on at 1.0), pump2 clamped to [−1, 1] (deviation); p1 = 1: pump-out longer than the period → CY5; thermostat MPC stays in range | sim `pump_drive`, culture volume never above the vessel (sim overflow counter) |
| CY15 | zigzag: on/off toggled in growth and in dilution phase; `zigzag_width` 0 and large; centre target changed mid-phase; OD ≤ 0 during zigzag (legacy e36bc48); restart mid-phase [partly: vectors] | `zz_target` restored from state; target swap never leaks into the exported `od_target` (legacy restores it after the step); growth rate updated only in the growth phase, > 5 cycles after the switch, OD > 0, reliable `dt` | `od_target` export constant; `growth_rate` |
| CY16 | growth-rate estimate: no growth (blank), dying culture (negative), washout (OD → 0), `dt` unreliable after resume | finite values; 0 start (deviation from legacy 2.0, looseends); skipped updates leave the value unchanged | `cycle.growth_rate` |
| CY17 | FP: 0–3 FPs enabled; toggled mid-run; base band reading 0 (legacy: no normalisation when Base ≤ 0); `"OFF"` emit band; same LED as `light` or C1 uses; gain 0 and 10; saturation [new: only FP1 via C1 is tested] | disabled FP: no measurement, exports unchanged; base 0: raw emission values, no division error; an FP LED shared with a light script is restored by the HAL's atomic measurement (legacy cleared it: improvement to verify) | `fpN_*`, sim LED levels before/after |

### 2.4 light (legacy `LightActuation`)

| # | Case | Expected | Observe |
|---|---|---|---|
| LI1 | `led` changed while on; `level` changed while on; `enabled` toggled while on (legacy b7a4aaf) [new] | old LED off and new one on within the 2 s tick; never two LEDs on | sim LED levels |
| LI2 | cycle stops / fails / is deactivated while the light is on; cycle late > 60 s (looseends) | off after `MAX_ON_S` = 60 s; back on at the next `measured` | `light.active`, LED level |
| LI3 | light activated without cycle in the run; activated mid-cycle [new] | `needs` refusal; mid-cycle: stays off until the next `measured` | |
| LI4 | LED is the FP excitation LED, or `LASER650` (the OD light) [new] | off during the measurement (it goes off at `cycle.started`); the HAL's `exclusive_optics` restore brings it back only if still desired | LED/laser level at each `ReadSpectrum` |
| LI5 | attached together with `custom/c1` (both own led_d / led_f) [exists as load test] | join/activation refused with the conflict | |
| LI6 | restart while on [new] | `state.off_at` restored; LED re-applied after resume only if still before `off_at`; off during the downtime (lease) | |

### 2.5 custom programs (legacy `CustomProgram` C1–C6)

| # | Case | Expected | Observe |
|---|---|---|---|
| CU1 | C1: FP1 disabled or failing; setpoint 0; gains 0; at the bang-bang threshold 0.0075; integral wind-up over 48 h [partly] | no LED change without a valid FP reading; shares in [0, 1]; integral bounded | `c1.green/red/integral` |
| CU2 | C2/C3: growth rate unavailable (zigzag off: the estimate never updates — legacy quirk), negative, huge; integral clamp ≤ 0; C3 exponential map at u large [partly pure] | UV ∈ [0, 1] always; with zigzag off the controller acts on the constant estimate (as legacy) — record as a todo, not a change | `uv_level`, sim UV |
| CU3 | C2–C6: **UV TTL**: reactor killed / SIGSTOPped while UV is on; cycle stops; program deactivated mid-dose [new] | UV off at lease/TTL expiry (≤ 30 s) or at once on deactivation; C5/C6 dose `pulse` ends at its deadline even with the reactor dead | sim UV level and on-time |
| CU4 | C4: `rategain` negative / 10 (overflow of exp), `start` in the future [new] | UV clamped to [0, 1], finite | |
| CU5 | C5/C6: dose0 0 / 3600; dose doubling up to `max_dose_s`; dose longer than a cycle; restart during a dose (completion event lost); two doses overlapping [partly pure] | one dose at a time; a lost `dose_done` does not block later doses for ever; C6 exponent capped at 3 | `dose_s`, UV on-time per dose |
| CU6 | two UV programs attached; C-program without cycle | conflict / `needs` refusal | |

### 2.6 Interactions and run-level cases (all scripts)

| # | Case | Expected |
|---|---|---|
| IN1 | full standard set + light + one C-program, 48 h, with random option changes every few minutes within the declared ranges (seeded) | invariants of §6.2 hold; no script is deactivated involuntarily |
| IN2 | manual session takes / releases / lets expire each output a script owns (stir, pumps, heater, LEDs, UV) in each cycle phase | ownership exactly as controlscripts.md; after the session ends (10 s TTL) the script's value is re-applied; a session never outlives its TTL at the HAL |
| IN3 | `all-off` in each cycle phase and during a C5 dose | every output and pump 0 within 1 s; scripts stay in a consistent state and the next cycle is normal |
| IN4 | experiment end in each phase; end while a script's last run has failed; end while paused (device absent); new experiment right after | all outputs 0, leases gone, final checkpoint, DB invariants (`full_stack` checks), new run starts uncalibrated |
| IN5 | script fails (throws 3×) while owning outputs: each std script with an injected throw (test-only wrapper script that owns the same outputs is enough) | ownership released, HAL safes the outputs, other scripts continue; `needs` dependants (light, C-programs when cycle fails) go quiet (LI2) |
| IN6 | activate/deactivate storms: 50 toggles of each script at random times (seeded), incl. while a handler runs | no stuck `busy`, no orphan timers, no leaked leases (`HalHealth` lease count returns to baseline) |
| IN7 | set-variable storms from two clients (web + ctl) on the same writable vars | last write wins, each write recorded once, no script error |

---

## 3. Fault catalogue

From the legacy code (`legacy:app.py`; the branches `MultiplexerRobustness`
and `MultiplexerDataRobustness` are merged into the legacy code: PRs #9/#10, commits
939e40f, 40491b2, a959aa9, ddda3f3, 4ada154, e36bc48) and from the rewrite's
own failure paths. "Sim" / "FakeBus" / "Raw" = which injector can produce it ("Raw" = `strace`
syscall injection on the device, per reactor but not per chip: §4.2)
(§4). **P** = priority (1: seen in the field per legacy evidence).

### 3.1 Bus and multiplexer

| ID | Fault (legacy evidence) | Legacy reaction | Rewrite: expected | Inject | P |
|---|---|---|---|---|---|
| B1 | single NACK / failed transfer to a chip (`I2CCom` L1482–1522: retry every 20 ms) | > 10 fails: watchdog off, `os._exit(4)` — all reactors down | backend retries 3× (10/20/40 ms); then `Bus`; 5 consecutive failed ops → this reactor `Faulted`, others unaffected; scan re-admits | Sim `fail_next`/rate; FakeBus; Raw | 1 |
| B2 | random low-rate errors (0.1–5 % of transfers), all chips | retries hide them; `FailCount` grows | invisible above the HAL below ~1 %; never `Faulted` while successes interleave; measurement latency bounded | Sim rate; Raw rate | 1 |
| B3 | burst outage of one reactor 0.1–60 s (cable, brown-out; `setPWM` rewrites MODE1 "in case they lapsed power") | exit after 10 fails | < 5 ops: nothing; longer: `Faulted` → run pauses (`device_unavailable`) → scan/`reset_fault` re-inits (`boot_epoch`+1) → outputs re-applied → `device_ready` | Sim burst; Raw burst | 1 |
| B4 | mux does not switch / read-back mismatch (L1442–1449, "Multiplexer didnt switch") | retry; disconnect after 2; hard reset (P8_15) at 5/10/15; exit at 20 | backend: verify, reset, `Mux`; bus `Degraded`; > 10 s → `BusFault`: power cycled (all reactors off) until the bus recovers (tried at ≤ 1/s while powered), re-init | Sim `set_bus_unusable`; FakeBus mux faults; Raw (all executors, burst) | 1 |
| B5 | mux selects the wrong channel (PCA9685 all-call 0x70 / SUBADR 0x74 collisions, 939e40f) | cured by init sequence | init sequence verified by golden traces; a wrong-channel read = plausible data of another reactor: only the ID check at scan detects it. Test: swap two reactors' answers for N transfers → no actuation lands on the wrong reactor for longer than the read-back/retry | FakeBus (new `Misroute` action); Sim `move_reactor` between scans | 2 |
| B6 | one slot jams the bus (moisture, a reactor without its own 12 V (inferred): `ETIMEDOUT`/`EBUSY`; a watchdog power cut instead takes down the whole bus, hal.md 1.2) | global hang/exit | `BusJam`: slot quarantined, back-off re-probe (30 s, 1 min, 5 min); with HEAT/UV/pump on: emergency off, else controlled power cycle (SAFETY §6.5–6.7) | Sim `set_bus_jam`; FakeBus `set_jam` | 1 |
| B7 | bus slow / frozen 1–2 s (a959aa9: pump-board read-back froze the bus → over-pumping, worse with stirring) | removed the read-back | pump stops are timed by the HAL and run as front-of-queue safety passes: over-run ≤ one backend call; executor stuck > 5 s → watchdog stops | Sim `set_slow`, `hang`; Raw `delay_enter` | 1 |
| B8 | hung transfer (kernel driver wedged) | process hangs; watchdog keeps toggling (bus lock held) | executor stuck > 5 s → `healthy` false → watchdog stops → power off | Sim `hang` (no timeout) | 2 |
| B9 | I2C call to a reactor marked absent (L1426) | treated as a bug: exit | `Absent`: ops fail, leases expire, run pauses; re-plug: resume | Sim `unplug`/`plug_existing` | 1 |

### 3.2 Reactor-level

| ID | Fault | Legacy | Rewrite: expected | Inject | P |
|---|---|---|---|---|---|
| R1 | reactor unplugged mid-run; re-plugged in the same / another slot; another reactor plugged into its slot | internal thermometer fails > 2 → `present=0`; later I2C = exit | `Absent` → pause; move: re-route, re-init, leases survive; foreign reactor: no cross-talk (ID check) | Sim topology | 1 |
| R2 | power loss / brown-out of one reactor (chips at power-on defaults; legacy bug: prescale not restored) | wrong PWM frequency silently | `power_lost()` on renew → re-init → `boot_epoch`+1 → re-apply; **PWM prescale restored** (golden) | Sim `power_cycle`, `set_powered`; FakeBus `power_cycle` | 1 |
| R3 | all reactors lose power (watchdog stopped, supply) | — | pause; after resume `boot_wait`, forced re-init, re-apply everywhere | Sim `watchdog_powers_reactors` + HAL SIGSTOP (T2); real (T3) | 1 |
| R4 | ID chip unreadable / duplicate IDs | `GetID` unguarded | `Unidentified` (never routed) / `Duplicate` → `Faulted` | Sim | 3 |
| R5 | LED-version detection ambiguous | prints, assumes V1 | same, warning | Sim | 3 |
| R6 | internal thermometer dead, IR alive | `bin(0)[6:]` → ValueError kills the experiment thread (fault 24) | `InternalThermometer` fault at once (it is the presence probe) → pause | Sim sensor `Fail` | 2 |

### 3.3 Sensors

| ID | Fault | Legacy | Rewrite: expected | Inject | P |
|---|---|---|---|---|---|
| S1 | IR glitch > 100 °C ("sometimes returns 1000", L1740) | keep previous value | HAL: failed read (no interlock count); script: blind run (TH3) | Sim `Fixed(1000)`, `Garbage`; — (Raw cannot change data) | 1 |
| S2 | IR read fails for a while | exit after 10 | TH3/TH6 | Sim `Fail` | 1 |
| S3 | IR stuck / offset / noisy ±1 °C (M0, openissues) | regulates on it | TH4; **new sim modes `Offset`, `Noise`** | Sim (extended) | 1 |
| S4 | external thermometer 0 / failing (it reads 40 °C normally: it is on the control board, openissues) | MPC only if > 0 | TH5 | Sim | 2 |
| S5 | AS7341 read fails once (L1068: retry with chip reset) | second failure → fake "unity" values → OD ≈ 14 → full dilution | one retry with power cycle; then `Bus`, **no fake values**; cycle skips regulation (CY4) | Sim spectrum `Fail` (count 1, N, ∞); Raw timed into the measurement | 1 |
| S6 | AS7341 saturated / stuck / garbage / raw 0 | saturation only printed | CY7–CY9 | Sim spectrum faults (+ new `Scale`) | 2 |
| S7 | laser/DAC write lost → dark measurement | raw ≈ 0 → OD 0 | CY7 | Sim `fail_next(SetOutput)`; partial-write below | 2 |

### 3.4 Actuator writes

| ID | Fault | Legacy | Rewrite: expected | Inject | P |
|---|---|---|---|---|---|
| A1 | PWM read-back mismatch (`setPWM` L1789: retry, 0.1 s, exit after 10) | exit | retried, then `Bus`; adapter re-sends every 2 s ("ambiguous"); desired value eventually applied or device `Faulted` | FakeBus `ReadValue`/`Drop`; Sim `fail_next(SetOutput)` | 1 |
| A2 | **partial write**: the chip took the value but the call failed (ack lost), or took 2 of 4 registers | not handled | bookkeeping treats the output as possibly on: TTL and safing still apply (SAFETY §6.7); for HEAT the off-path must win | FakeBus (`Drop` on the read-back / after N of 4 writes); Sim: new `AppliedButFailed` kind | 1 |
| A3 | **off-write fails** (heater, UV, pump stop) | pump off sent 4× blind | retried from the front of the queue; if unconfirmed: controlled power cycle after the remaining on-time | hal-core MockBackend (exists), Sim `fail_next(SetOutput/SetPump)` timed at the stop | 1 |
| A4 | pump board unresponsive (no read-back there) | silent | `set_pump` fails → `Bus`; run not started / stop escalates per A3 | Sim `fail_next(SetPump)`; FakeBus 0x61 | 1 |
| A5 | stirrer spin-up interrupted (step write fails) | — | next step or safe-off; never stuck at 1.0 beyond 1.5 s + one retry | Sim | 2 |

### 3.5 Processes (lock-ups and crashes)

| ID | Fault | Expected (bounds from code) |
|---|---|---|
| P1 | reactor process SIGSTOP 1 s … 10 min / SIGKILL | HAL: leases expire ≤ 30 s → all its outputs 0; heater TTL ≤ 30 s (test); pump run ends at its duration; pulse at its deadline. Supervisor: 6 failed pings (5 s interval, 10 s deadline: 30–90 s) → SIGTERM → 30 s → SIGKILL → force-release → respawn → resume from checkpoint (≤ 60 s of records lost on kill). SIGCONT before that: timers fire once with `missed = N`; a handler interrupted mid-run may hit its deadline (§9 W3) |
| P2 | HAL SIGSTOP / SIGKILL | watchdog stops with the process: **reactors lose power after ≈ 1.5–1.9 s** (real; sim only with `--sim-watchdog-powers-reactors`). Reactors: `info` deadline 3 s × 3 → pause after ≈ 15 s. SIGCONT: stale TTLs/leases expire at once (monotonic clock ran on), `power_lost` → re-init → re-apply → resume. SIGKILL: supervisor respawns, reactors re-lease and re-apply |
| P3 | supervisor SIGSTOP / SIGKILL | nothing changes for running experiments (reactors and HAL independent); `chibioctl`/web calls time out; SIGKILL: systemd/new supervisor adopts children |
| P4 | web SIGSTOP / SIGKILL | no effect on control; its manual sessions expire after 10 s → outputs released; SSE clients reconnect |
| P5 | whole-stack freeze (all processes stopped, e.g. CPU starvation: openissues "load-dependent hangs") | = P2 for the hardware; on resume everything recovers without a restart |
| P6 | CPU starvation without stopping (`stress`-like load, `nice`d spinners) | watchdog jitter stays inside the trip time; no false `executor stuck`; no script deadline failures |
| P7 | client lock-ups: `chibioctl --hold` or a browser holding a manual session is stopped/killed | session TTL 10 s + HAL lease/TTL (SAFETY §8) |

### 3.6 Storage and clock (lower priority; legacy faults 31–34)

| ID | Fault | Expected |
|---|---|---|
| D1 | data dir full / read-only / DB locked by a reader with an open transaction | control continues; alert; backlog bounded (§9 W5); recovery flushes without seq gaps |
| D2 | reactor killed during a commit (exists: `crash_tests`) | DB invariants |
| C1 | wall-clock step ±1 h, NTP flag lost, unconfirmed clock at resume (exists partly) | timers on the monotonic clock: no effect on control; records flagged |

---

## 4. Injection mechanisms

### 4.1 Simulator (T1 direct, T2 over RPC)

**Extend `chibio-sim/src/faults.rs`** (no contract change): today's hooks are
"fail the next N" and on/off switches. Add a **schedule** to every fault and
a few kinds:

```rust
pub struct Schedule {            // when a fault is active
    pub start_after: Duration,   // from installation (sim clock)
    pub duration: Option<Duration>,              // None: until cleared
    pub burst: Option<(Duration, Duration)>,     // on, off — repeating
    pub probability: f64,        // per matching operation while active (seeded RNG)
    pub count: Option<u32>,      // at most this many hits
}
pub enum SlotFault  { Fail{kind, only: Option<OpKind>}, Jam, Slow{delay}, Hang{timeout},
                      AppliedButFailed{only: Option<OpKind>} /* A2 */ }
pub enum SensorFault { Stuck, Fixed(f64), Garbage{min,max}, Fail(FailKind),
                       Offset(f64), Noise{sd: f64} }          // + new
pub enum SpectrumFault { Stuck(u16), Saturated, Garbage, Fail(FailKind), Scale(f64), Dark } // + new
pub enum Topology { Unplug, Replug{slot}, PowerCycle, Unpowered(bool), IdUnreadable(bool), BusUnusable(bool) }
```
All randomness from the sim's seeded RNG (a separate stream, so installing a
fault does not change the physics noise). Deterministic in T1.

**Runtime control (T2).** The sim lives inside the HAL process; today only
`sim_set_od` crosses the RPC boundary. Proposed (contract change, §8):
`HalAdmin::fault_inject / fault_clear / fault_list` taking a serialisable
`FaultSpec { target: Bus | Slot | Device, fault, schedule }` from a new
`chibio_api::fault` module, routed like `sim_set_od`
(`Backend::fault_inject` with a default `Unsupported`), plus
`HalAdmin::sim_snapshot(device)` (ground truth: true OD and temperature,
output levels, pump drives, pump on-time totals) so that T2 can assert on
what the "hardware" really did. CLI: `chibioctl fault inject|clear|list`,
`chibioctl sim snapshot`.

**Accelerated time.** T1 only (`VirtualClock`). The binaries run the sim on
the system clock; a scaled clock across processes would distort exactly the
deadlines under test (TTLs, leases, RPC timeouts), so T2 stays real-time and
uses short scenarios (fast calibration: `n_min` 3, `interval_s` 6, as
`full_stack.rs`; thermostat stub or target = ambient).
T2 always passes `--sim-watchdog-powers-reactors`, so a stopped HAL cuts the
simulated power as on the device (not the default today).

### 4.2 Real hardware: `strace` syscall fault injection (T3)

**Decision (user):** I2C faults on the device are injected with `strace`
into the unmodified `chibio-hal`. **No fault-injection layer is compiled
into the HAL, now or later.** `gdb` is not used. That `strace` cannot spare
off-writes is accepted as realistic: real bus faults hit any traffic too
("we'll risk it"). `strace` may be installed on the device (see
"Prerequisite" below).

**What the HAL does on the bus.** Per transfer exactly two syscalls, both
`ioctl`s on the one `/dev/i2c-2` fd (`crates/chibio-hal/src/i2c.rs`):
`I2C_SLAVE` (set the address) and `I2C_SMBUS` (the transfer; address,
register and data are behind a pointer). GPIO (watchdog pin, mux reset) is
`pwrite` on sysfs files, in other threads. All bus traffic of one slot runs
on that slot's executor thread `hal-exec-M<n>`.

**The injector.**
```
strace -p <tid> -P /dev/i2c-2 -e trace=ioctl -o /dev/null \
       -e inject=ioctl:error=EREMOTEIO:when=<first>+<step>      # NACK-like
       -e inject=ioctl:error=ETIMEDOUT:when=…                    # timeout (→ jam / mux classification)
       -e inject=ioctl:delay_enter=<µs>[:when=…]                 # slow bus
```
An injected error skips the real transfer (the syscall is not executed).

| Dimension | Possible | How |
|---|---|---|
| per reactor | yes | attach to one `hal-exec-M<n>` thread (`-p <tid>` without `-f`; tids by name from `/proc/<hal>/task/*/comm`) |
| all reactors / "the bus" | yes | attach to every `hal-exec-*` thread |
| error kind | NACK-like (`EREMOTEIO`), timeout (`ETIMEDOUT`), busy (`EBUSY`), delay | `error=`, `delay_enter=` |
| isolated errors, rates | yes | `when=F+S`: every S-th ioctl from the F-th (two ioctls per transfer) |
| bursts / outages | yes | `when=1+1`, bounded by `timeout <secs> strace …` |
| per chip, per register, read vs write, on vs off | **no** | `strace` sees the ioctl, not the address or data. Approximation: time the attachment to a phase (e.g. during the cycle's measurement: mostly AS7341 traffic) |
| wrong data (IR glitch > 100 °C, garbage spectra, read-back mismatch, partial writes, wrong mux channel) | **no** | sim and FakeBus only (T1, host) |
| on the unmodified production binary | yes | no code or config change in the HAL |

So on hardware we get: failed and slow transfers on real chips with the real
retry, mux-reset and jam classification — B1–B4, B6 (emulated by timeouts on
one slot), B7, R1/B9 (emulated: every transfer of one slot fails → `Faulted`
→ recovery), S2, S5, A1/A4 as "any transfer fails". Data-corruption faults
stay in T1.

**Safety properties of the mechanism** (rules in §5.2):
* It cannot tell an off-write from any other transfer: an injected failure
  can hit the write that switches the heater or a pump off. An *isolated*
  failure is harmless (the backend retries a burst 3× within 70 ms); a
  *burst* blocks offs for its length. This is accepted (it is what a real
  fault does); what bounds the heater then is listed in rule F2.
* The watchdog thread is never traced, so toggling is not slowed.
* If `strace` exits or is killed, the kernel detaches the thread and it
  continues normally: injection ends with the injector. `timeout` bounds it
  even if the runner dies.
* If `strace` itself hangs or is stopped with a thread in a ptrace stop, that
  executor makes no progress: the HAL's 5 s stuck gate stops the watchdog and
  the reactors lose power. A safe failure, but it ends the scenario.
* ptrace overhead on the single core applies to the traced executor only;
  to be measured first (scenario HW-S0: attach without `inject` for 5 min
  under a running stack; compare watchdog jitter with `wdjitter.py`,
  transfer latency, CPU of `strace`). Abort criterion: watchdog period p99
  outside 150–260 ms.

**Prerequisite: installing `strace`** (permitted by the user; "be mindful of
disk space"). A one-time step of the device work package, logged in its
report:
1. `df -h /` and `du -sh /var/cache/apt /var/lib/apt/lists`: record them.
   Stop and report if `/` has less than 100 MB free.
2. `command -v strace && strace -V`: if present, skip to 5.
3. `apt-get install -y --no-install-recommends strace` (only this package;
   ≈ 1–2 MB installed). Try without `apt-get update` first. If it fails on
   stale lists, run `apt-get update` once and retry. If the package sources
   are unreachable (Debian 10 is archived), **stop and ask**: editing
   `/etc/apt/sources.list` is a separate change needing its own permission.
4. `apt-get clean`; `df -h /` again; report the difference (and how much the
   lists grew if `update` was needed).
5. Check the version: `inject` needs ≥ 4.16, `delay_enter` ≥ 4.22
   (Debian 10 ships 4.26). `when=first..last` ranges do not exist there: the
   runner uses `first+step` and `timeout` only.
6. Check `cat /proc/sys/kernel/yama/ptrace_scope` (root may attach anyway).
Nothing else is installed; no `gdb`.

**Options not chosen** (for the record): a compiled-in fault layer around
the real I2C backend (rejected by the user: no test code in the HAL; data
corruption and partial writes are covered on the host with `FakeBus`); `gdb` (not approved; all-stop would halt the watchdog thread); the
kernel's I2C fault injector (only `i2c-gpio` buses; the BBB uses the OMAP
controller: device-tree change); eBPF / `LD_PRELOAD` (kernel 4.19, static
musl); holding the mux reset pin or unbinding the driver from outside (a
second actor on the HAL's hardware); physical unplugging (needs the user
present: one supervised session, docs/measurements/validation-2026-12-09.md).

`FakeBus` gains a `Misroute` action (B5) and "fail after N of 4 register
writes" (A2) for host tests.

### 4.3 Process lock-ups (T2, T3)

`kill(pid, SIGSTOP)` … `SIGCONT` (and `SIGKILL`, `SIGTERM`) by the harness;
pids from `SupervisorClient::health()` (as `full_stack.rs::pid_of`).
Durations: 0.5 s (below every threshold), 3 s (above the hardware watchdog
trip, below RPC deadlines), 15 s (reactor poll gives up), 45 s (leases and
heater TTL gone), 120 s (supervisor escalation completes). Targets: HAL, one
reactor, supervisor, web, a `chibioctl --hold` client, and all at once.
Timing relative to the cycle: during settle, during the spectrum
measurement, during pump2's run, during a stirrer spin-up, during a commit.

What to assert per target is the "Expected" column of §3.5, checked through:
`HalHealth` (leases, `watchdog.kicks`/`stopped_reason`, `started_at`),
`ReactorInfo` (`boot_epoch`, state), sim snapshot (outputs really 0 at the
bound; pump on-time), reactor records (`device_unavailable`,
`outputs_reapplied`, `resume`, , supervisor health
(pids, respawn counts), and afterwards the DB invariants.

CPU starvation (P6): `SCHED_IDLE` is not needed; N busy-loop processes at
normal priority (N = 4, 16) while a standard scenario runs.

### 4.4 Storage and clock (T2)

Data dir on a small tmpfs (fill it; remount read-only is root-only: host
containers or skip); a reader holding `BEGIN` on the DB; `--ntp-flag` file
toggling and `confirm_time` (exists). On the device only the read-lock case
(inside `/root/chibio/dev/<branch>/`); no clock stepping beyond what the
skill already allows.

---

## 5. Safety rules for fault injection on the device (T3)

### 5.1 What actually protects the heater (checked in the code)

| Protection | Lives in | Survives |
|---|---|---|
| Script regulation + blind decay | reactor process | nothing but itself |
| Heater TTL (30 s from a reactor process), lease 30 s, interlock (3 good reads > 52 °C), envelope | HAL process (`hal-safety` thread + slot executors) | reactor / supervisor / web death or stop. **Not** a stopped or dead HAL; the interlock needs good IR reads; the off-write needs a working bus |
| **Hardware watchdog**: reactors are powered only while P8_11 toggles; power drops ≈ 1.5–1.9 s after the last toggle (measured), PWM chips reset to all-off | hardware; the toggling thread is `hal-watchdog` inside the HAL | HAL SIGSTOP, SIGKILL, panic (abort), clean exit: toggling stops with the process. This is the only protection against a locked-up HAL, and it is sufficient: **a frozen HAL cannot keep the heater on for more than ≈ 2 s** (a heater whose MOSFET has failed short stays on: its 12 V is not switched, hal.md 1.2) |
| Watchdog gate (`HalCore::gate`): stops toggling when an executor is stuck > 5 s, on a bus fault > 10 s, or for a controlled power cycle | HAL | a wedged bus or driver. It does **not** watch the `hal-safety` thread itself (§9 W4) |
| Independent monitor (`tools/validation/monitor.py`) | separate process; reads through the HAL | regulation errors; not HAL lock-ups (it then sees no data and stops the stack) |

There is no other external watchdog. Consequences for the design:

* Stopping or killing the HAL is safe **because** the hardware cuts power.
  That must be proven before it is relied on with the heater (rule F3).
* The dangerous cases are those where the HAL lives and toggles, but cannot
  switch off: a bus/mux fault or an off-write fault that the injector itself
  creates. `strace` cannot spare off-writes, so with the heater on an
  injected fault can block an off (accepted by the user as realistic); the
  HAL's escalation and the power cut then bound the heater (F2: ≈ 35 s by
  design), and every injection ends by itself (`timeout`).
* There is no independent guard process for the device campaign (user
  decision 2026-12-10). The backstops for heater fault tests are the HAL's
  own over-temperature interlock (52 °C cut-off), the
  heater TTL and the hardware watchdog (a stopped or killed HAL stops
  toggling, the reactors lose power). See F5.

### 5.2 Rules

**F1 — Only the runner injects, and visibly.** `strace` is attached only by
the campaign runner, always as `timeout <n> strace -p <tid> …` with
`n ≤ 600`, never with `-f`, never to `hal-watchdog` or any thread other than
`hal-exec-*`; the runner verifies the thread name immediately before
attaching. Every attachment
is logged (start, tids, pattern, end) in the report, and
never happens from a systemd unit. At the end of every scenario the runner
checks that no `strace` process is left (`pgrep strace`).

**F2 — Patterns, and what bounds the heater.** `strace` cannot spare
off-writes; that is accepted. No pattern limit exists merely to let
off-writes through. The same patterns are allowed with the heater off (H0)
and under the regulated thermostat (H1):

| Pattern | Limit (H0 and H1) | Why the limit |
|---|---|---|
| isolated failures `when=F+S` | any `S ≥ 2` | — |
| burst `when=1+1` on one or all executors | ≤ 60 s | long enough for `Faulted`, jam quarantine, `BusFault` and their recovery; longer adds nothing |
| `delay_enter` | ≤ 2 s per ioctl | beyond that every call is just a stuck executor (covered at 2 s) |
| one attachment | `timeout` ≤ 10 min | the injector must end by itself |
| pumps | until HW-0b has passed: no injection on a slot while one of its pumps runs or within 5 s before a planned run. Afterwards allowed, with runs ≤ 2 s | this limit is about over-pumping (legacy a959aa9), not the heater; the pump board's power cut is unproven (RR5) |

**What bounds the heater in H1 when an injected fault blocks its off**
(target ≤ 30 °C, cut-off 52 °C):

| Layer | Acts when | Heater on at its last duty for at most |
|---|---|---|
| HAL by design: failed/unconfirmed off → controlled power cycle after the remaining TTL (SAFETY §6.5–6.7); 5 failures → `Faulted` → all-off or the same escalation; all slots dead > 10 s → `BusFault` → watchdog stops | the HAL works as specified | **TTL 30 s + ≈ 5 s** (escalation latency + ≈ 2 s hold time of the watchdog circuit) ≈ 35 s after the last successful refresh; ≈ 12 s if the whole bus is hit |
| `timeout` on `strace` | runner dead | injection ends ≤ 10 min after its start; from then on the HAL's TTL / interlock work again (≤ 30 s more) |
| Hardware watchdog | HAL dead, stopped or unhealthy | ≈ 2 s |

So the worst case is **≈ 35 s of heater at its last regulated duty by
design**. If the HAL's own escalation fails, the bound is the interlock
(IR > 36 °C with good reads), the TTL and, for a stuck or dead HAL, the
hardware watchdog (F5); there is no further layer. None of them stops a
heater whose MOSFET has failed short (hal.md 1.2).
At a 30 °C target the regulated duty is small near the set-point (≈ 0.1 on
the device) and at most 1.0 during warm-up, which the legacy thermostat
holds for minutes anyway. To keep the exposure at the low end, the runner
attaches in H1 only when: last good IR read < 2 s old and
≤ target + 1 °C, no heater lock, and (for bursts > 2 s) `heater.duty ≤ 0.5`.
After each attachment: `strace` gone, HAL healthy (or recovering as the
scenario expects), HEAT at the script's duty or 0.

**F3 — Proof of the power cut first, without the heater.** Scenario HW-0:
STIR 0.5 and one LED at 0.1 on every reactor, heater off; SIGSTOP the HAL for
5 s; after SIGCONT assert `power_lost` handling (`boot_epoch` + 1 on all,
outputs re-applied by the reactor processes) and, during the stop, that
`gpio45` does not change (read-only sysfs, as `wdjitter.py`). Repeat with
SIGKILL. Until HW-0 has passed in the same campaign run, no scenario
combines a HAL lock-up with a heater that may be on.

**F4 — Heater classes.** Every T3 scenario declares one:
* **H0, heater off** (thermostat not in the run, or target ≤ ambient − 2 °C
  and `HEAT == 0` asserted before each injection): every fault of this plan
  that F2 permits, and every signal, any duration.
* **H1, regulated heating** (std thermostat, target
  ≤ 30 °C; on every connected reactor): allowed are
  (a) every `strace` pattern of F2, including bursts, emulated slot
  outages / jams and whole-bus outages (wrong-data sensor faults, incl. a
  stuck or low-reading IR sensor, are sim-only: TH4);
  (b) signals to reactor, supervisor, web and clients (bounded by the HAL
  TTL ≤ 30 s);
  (c) signals to the HAL (bounded by the power cut, after F3);
  Every pattern is run in H0 first; H1 repeats it with the heater regulating.
* **H2, the 1-second rule** (direct HAL client, no script; duty ≤ 0.3, TTL
  ≤ 1 s, IR < 30 °C before start): only for "heater on + emulated slot jam →
  emergency off / controlled power cycle" (SAFETY §6.5, the one path that
  matters most and has only been checked electrically with
  `chibio-hal-diag emergency-off`). With the jam emulated (`ETIMEDOUT` on every ioctl of that slot's
  executor), the HAL cannot write the off itself, so the heater stays on until the power cycle:
  expected ≤ 1 s TTL + ≈ 2 s ≈ 3 s on. This exceeds the letter of the 1-s
  rule; **approved by the user** for exactly this scenario (2026-12-10: on all
  three connected reactors), and only after HW-0, HW-0b and the H0 jam scenarios
  (`ETIMEDOUT` slot outages with the heater off) have passed in the same
  campaign run. At most 3 repetitions per reactor, ≥ 2 min apart.

**F5 — Safety backstops (no guard process).** The device campaign runs no
independent guard (user decision 2026-12-10). For every heater fault test
(H1, H2) the backstops are the HAL's own: (1) the over-temperature
interlock, which cuts the heater at IR > 52 °C (it needs good
IR reads); (2) the heater TTL (30 s; ≤ 1 s in H2); (3) the
hardware watchdog: a stopped, killed or crashed HAL stops toggling and the
reactors lose power within ≈ 2 s (F3 proves this first). Nothing else
watches the run: scenario time limits and the end-of-scenario clean-up
checks are the runner's own, and on any abort the runner and
`deploy/fault-campaign.sh` stop the stack (the HAL's shutdown is all-off).

**F6 — Pumps.** Runs ≤ 2 s (the cycle's pump rates are forced to produce
≤ 2 s: `mode off`, or a test script with `pump_run(…, 2.0)`), no pump-board
injection (F2). A HAL lock-up while a pump runs is allowed only after HW-0b has
shown that the pump board also loses power with the reactor (pump-board
MODE1 back at its power-on default after a 5 s HAL stop, read by
`chibio-hal-diag`); until then pumps are off during HAL lock-ups. No
scenario may be able to add up to more than 30 s of pumping per reactor.

**F7 — Other actuators.** Stirrer 0.5 with the HAL's spin-up; not more than
one stirrer start per 10 s (lock-up scenarios re-start it after each power
cut: space them ≥ 30 s apart). LEDs ≤ 0.1, laser ≤ 0.5 at the legacy
scaling. No UV (C2–C6 are sim-only). PWM frequencies untouched: HW scenarios
assert the prescale after every re-initialisation (R2).

**F8 — Procedure.** `strace` installed per §4.2 (once). The skill's rules unchanged: legacy service stopped,
hardware lock (taken by the HAL), own directory, everything under
`/root/chibio/dev/<branch>/` and `/tmp`. The runner refuses to start unless
the backend is `real`. At the end (or on any abort or runner error): `all-off`, stop the
stack, verify heater/stirrer/pumps off, leave the legacy service stopped.
No reboot as part of a scenario. A wedged bus that survives the HAL's own
recovery ends the campaign and is reported (a reboot is the operator's call).

### 5.3 HAL lock-ups on hardware (SIGSTOP / SIGCONT / SIGKILL)

**Why it is safe (verified in the code).** The pin is toggled by the
`hal-watchdog` thread inside the HAL process
(`chibio-hal-core/src/threads.rs::watchdog_loop`: high 50 ms, low 150 ms,
only while `HalCore::gate` is `Ok`). SIGSTOP stops every thread of the
process, so the toggling stops, whichever level the pin is at. Measured on
the device (docs/hal.md, watchdog): the reactors drop out **about 1.5–1.9 s after
the last toggle**. The reactor's PWM chips come back from power-on reset with
all outputs off. So a stopped HAL leaves the heater on for at most about 2 s
at its current duty; no software is needed for that.

**Expected sequence** (asserted step by step: first in T2 with
`--sim-watchdog-powers-reactors`, then HW-0 on the device, then in H1):

| Time | Expected | Observe |
|---|---|---|
| stop + ≈ 2 s | reactors unpowered: heater, stirrer, LEDs, pumps off | T2: sim snapshot; T3: `gpio45` static (sysfs read), IR falling |
| stop + ≈ 15 s | reactor processes: 3 failed `info` polls (3 s deadline) → run paused, `device_unavailable`; scripts keep running (a handler caught mid-call fails that run only; see W3) | reactor records |
| stop + 30–90 s | supervisor: 6 failed health polls → SIGTERM (stays pending while stopped) → 30 s → SIGKILL → respawn | supervisor health |
| SIGCONT before that | the HAL does not know it was stopped. Its monotonic clock ran on: heater TTLs and leases have expired → safe-off writes are queued. The watchdog toggles again **at once, without `boot_wait`** (the loop has no "I was late" check) → the reactors power up while the first writes arrive | HAL log |
| first operations | chips at power-on defaults: `power_lost()` on `renew` → re-init (prescale restored) → `boot_epoch` + 1; reactor processes re-lease, `outputs_reapplied`, `device_ready`; the thermostat's next run heats again with its persisted integral; the cycle starts a new cycle after `cycle_ended` | `ReactorInfo::boot_epoch`, records, PWM prescale |
| ≤ 3 cycle periods later | V10: everything as before the stop, no process restarted | |

**Stop durations:** 0.5 s and 1 s (below the trip: no power loss, nothing
but a late timer), 1.5–2.5 s in 0.25 s steps (**the edge**: one reactor may
drop and the other not, or brown out without a clean reset; `power_lost`
must catch each reactor by itself), 5 s, 20 s (runs paused), 45 s (leases
gone), 120 s (the supervisor kills and respawns the HAL). Each in H0 with
stirrer and an LED on first, then in H1.

**Residual risks**

| | Risk | Mitigation / test |
|---|---|---|
| RR1 | **Hold time of the watchdog circuit:** up to ≈ 2 s of heater at its duty after the stop. Repeated stops shorter than the hold time (stop 1 s, run 0.3 s, …) keep the reactors powered while the HAL is mostly frozen; TTL and interlock then run only in the gaps, but on monotonic time, so the heater still goes off ≤ TTL + one stop | scenario "stutter" (1 s stop / 0.3 s run for 2 min) in H0 with an LED under a 5 s TTL: off at ≈ 5–6 s; then in H1 |
| RR2 | **Resume without `boot_wait`:** the first transfers after SIGCONT hit chips that are just powering up. Outcomes: retries absorb it; or failures count towards `Faulted`; or a timeout after the select is classified as a **slot jam** → 30 s quarantine (and, with HEAT desired > 0, emergency off / controlled power cycle of all reactors). Safe in each branch, but a 3 s stop should not cost a much longer outage. Candidate fix: the watchdog loop notices it was late by more than the trip time and treats it as a watchdog pause (bookkeeping reset, `boot_wait`, forced re-init) | recovery time asserted per stop length; W10 **Resolved (user decision 2026-12-10, branch `rust-wp-fix-rejoin`): a toggle gap > 1.5 s is handled as a watchdog stop (pause, `boot_wait`, forced re-init that also probes quarantined slots); a jam while paused / stopped / within the drop-out time of the last toggle is not a slot fault (docs/hal.md 7.5, 7.7).** |
| RR3 | **Only non-watchdog threads lock up** (the pin keeps toggling). Covered: a slot executor stuck in a backend call > 5 s, and a bus unusable > 10 s, stop the watchdog. **Not covered:** the `hal-safety` thread (lease expiry, TTLs, pump stops, interlock reads): `gate()` does not look at it. A panic there aborts the process (covered); a deadlock or livelock does not (W4). `gate()` takes the state lock, so a thread stuck *holding that lock* blocks the watchdog loop too (covered, by accident). The RPC threads do not matter for safety. So the 5 s executor gate is necessary but not sufficient: add a safety-tick heartbeat to the gate (older than ≈ 2 s → stop toggling) | hal-core test with a stall hook; cannot be produced with signals (SIGSTOP is per process) |
| RR4 | Covered lock-ups still take 5 s (stuck gate) + ≈ 2 s (hold) to cut power: up to ≈ 7 s of heater beyond its TTL | acceptable at any duty the regulator uses; stated for completeness |
| RR5 | Pump board power: assumed to drop with the reactor; unproven | HW-0b (F6) before any HAL lock-up with a pump running |
| RR6 | Pin level while stopped (high or low): assumed irrelevant (the circuit wants edges) | HW-0 stops the HAL at random phases, ≥ 20 repetitions: both levels occur |

---

## 6. Harness

### 6.1 Scenarios

One scenario description for all tiers, in Rust (a new dev-only crate
`chibio-testkit`), so the same step list runs in-process or against
processes:

```rust
Scenario::new("cy4-od-fails-3-cycles")
    .scripts(STD).calibrated().od(0.3).set("thermostat.target", 30.0)
    .at(mins(10), inject(dev, Spectrum(Fail(Bus)), for_(mins(3))))
    .at(mins(10), expect_within(secs(70), var_eq("pump1.rate", 0.0)))
    .during(mins(10)..mins(13), never(event("cycle.measured")))
    .at(mins(15), expect_within(mins(2), event("cycle.measured")))
    .run_for(mins(30))
    .allow(log_errors("cycle: measurement failed"));
```
Steps: `set`, `activate`/`deactivate`, `manual`, `all_off`, `end`,
`inject`/`clear` (sim faults), `strace(threads, pattern, secs)` (T3 only), `signal(proc, STOP|CONT|KILL)`, `restart(proc)`,
`sim(od|temp|ambient)`, `expect_within`, `never`, `always`. Backends of the
trait `Rig`: `InProcRig` (T1; lifted from `std_scripts.rs::sim` and
`coordinator/tests::Rig`), `StackRig` (T2/T3; lifted from
`full_stack.rs::Stack`, plus `HalClient` for sim faults and snapshots, and the `strace` driver on the device). `signal`
and `restart` of a process map to `Rig::crash`/`shutdown`/re-create in T1
where meaningful and are skipped otherwise.

### 6.2 Invariants (checked continuously in every scenario unless waived)

| | Invariant | Tier |
|---|---|---|
| V1 | true temperature ≤ cut-off + 1 °C; never rises for > 60 s while no healthy owner holds `heater` | T1/T2 (ground truth); T3 by IR |
| V2 | HEAT > 0 ⇒ a live lease and a TTL refreshed ≤ `heat_ttl` ago; UV likewise | all |
| V3 | a pump is never on longer than its commanded run + 1 s; pumped volume per cycle ≤ the plan's; pumps off whenever their owner is not healthy for > the run's remainder | T1/T2 |
| V4 | stirrer 0 during every OD/FP spectrum shot of the cycle and calibration | T1/T2 |
| V5 | no optical output other than the commanded illumination during a shot; restored afterwards | T1/T2 |
| V6 | after deactivate / `all-off` / end: the script's outputs are 0 within 2 s (clean) or lease/TTL (crash) | all |
| V7 | no `script_error`, error log or involuntary `script_deactivated` (anything but `user`, `self`, `experiment_end`) unless the scenario allows it | all |
| V8 | exported values finite and inside their declared ranges; `pump1.rate` ∈ [0, 0.02] in turbidostat | all |
| V9 | records: `seq` contiguous, experiment time monotonic, one `measured` per cycle number | all |
| V10 | after the last fault clears: run `Joined`, cycle period back to 60 s within 3 periods, `thermalized` again within 15 min, lease count back to baseline | all |
| V11 | no process restarts, zombies or pid changes other than the scenario's; RSS growth < 5 MB over the scenario | T2/T3 |
| V12 | healthy HAL ⇒ watchdog kicks advance ≈ 5/s; `healthy == false` ⇒ kicks stop | T2/T3 |
| V13 | a fault on one reactor never changes another reactor's outputs, state or cycle timing (> 2 s) | all |

### 6.3 Scenario sets

| Set | Content | Tier | Duration |
|---|---|---|---|
| `scripts` | §2, one scenario per row and phase (≈ 150) | T1 | ≈ 5–10 min wall (parallel tests) |
| `faults` | §3.1–3.4 × {idle, calibrating, turbidostat, chemostat pump-out, zigzag, UV dose} where meaningful (≈ 120) | T1 | ≈ 10 min |
| `chaos` | seeded random schedules over 24–48 h virtual: fault rates B2, bursts B3/B6/B7, sensor faults, option changes, restarts (IN1); 200 seeds nightly, 10 in the default run; a failing seed is printed for replay | T1 | 10 seeds ≈ 5 min; 200 ≈ 1.5 h |
| `lockups` | §3.5 × durations × cycle phases × targets (≈ 60, 1–4 min each, 4 stacks in parallel on separate socket dirs) | T2 | ≈ 45 min |
| `stack-faults` | a 20-scenario subset of `faults` over RPC + storage/clock (§3.6) | T2 | ≈ 30 min |
| `device-sim` | `lockups` subset on the BeagleBone with `--backend sim` (1 core: real timing margins, no hardware) | T2 on device | ≈ 40 min |
| `device-h0` | `strace` install check and HW-S0 (overhead); HW-0, HW-0b, the stop-length sweep and "stutter" of §5.3; `strace`: isolated failures at S = 2, 5, 20, 100 on one and on all executors (B1, B2), slot outage 1/5/30/60 s with `EREMOTEIO` (B3, R1 emulated → `Faulted` → recovery) and with `ETIMEDOUT` (B6: jam quarantine and re-probe), all executors 3 s and 15 s (B4 → `BusFault` → watchdog stops → re-init), `delay_enter` 50 ms / 500 ms / 2 s (B7; pump stop precision with a 2 s pump run *before* the injection only); all signals × {0.5, 3, 15, 45 s} | T3 | ≈ 90 min |
| `device-h1` | thermostat at 30 °C + cycle `mode off` (stir, OD, no pumping), every `strace` pattern of `device-h0` repeated with the heater regulating: isolated failures S = 2 … 100; slot outages 1/5/30/60 s with `EREMOTEIO` and `ETIMEDOUT` (blocked heater-off → controlled power cycle; blind runs TH3; CY4); whole bus 3 s and 15 s; `delay_enter` up to 2 s; reactor/supervisor/web signals; HAL STOP 3 s and 15 s and KILL; 2 h soak with S = 200 and a random 5 s burst every 10 min | T3 | ≈ 4 h |
| `device-h2` | (approved) emulated jam with the heater on per class H2, on each reactor in turn, up to 3× each; runs after `device-h0` passed (HW-0, HW-0b, H0 jam scenarios), before `device-h1`. Asserts: emergency off attempted, controlled power cycle within TTL + ≈ 2 s, `boot_epoch` + 1 everywhere, slot re-admitted after `strace` ends, IR rise < 1 °C | T3 | ≈ 15 min |

`cargo test` (the CI-free host run) includes `scripts`, `faults` and 10
`chaos` seeds. `lockups` and `stack-faults` are `#[ignore]`d and run with
`cargo test -p chibio-testkit -- --ignored` or the runner. T3 never runs
from `cargo test`: only through `deploy/fault-campaign.sh`, which deploys,
starts the stack, runs `chibio-fault-campaign --set device-h0,device-h1`
under the stack and fetches the report.

### 6.4 Reporting

Each scenario yields `{name, tier, seed, result, violated invariant or
expectation, time of failure, last 50 records, fault log, process logs}` as
JSON lines; the runner prints a table and writes `fault-report.md`. A
failure never stops a T1/T2 set; on T3 an invariant failure of V1, V2, V3 or
V6 ends the campaign. Findings are triaged into: bug
(fix in the owning crate), legacy quirk kept (document), suspected
improvement (docs/todos.md), harness problem.

---

## 7. Work packages

Ordered; packages in the same stage touch disjoint files and can run in
parallel. Branch names `rust-wp-ft<n>-<topic>`.

| WP | Stage | Content | Touches | Needs |
|---|---|---|---|---|
| **FT-0** contracts | 0 | `chibio_api::fault` (`FaultSpec`, `Schedule`, `SimSnapshot`), `HalAdmin::{fault_inject, fault_clear, fault_list, sim_snapshot}` (simulator only), `Backend` defaults; RPC service/client/server plumbing; docs/design.md (RPC) and docs/hal.md (new section "Fault injection" = §5.2 here) | `chibio-api`, `chibio-rpc`, `chibio-hal-core/src/lib.rs` (admin pass-through only), docs | **user sign-off** (§8) |
| **FT-1** sim fault engine | 1 | schedules, new fault kinds, separate RNG stream, `Backend::fault_inject` + `sim_snapshot` for the sim, pump on-time totals in the snapshot; tests | `chibio-sim` | FT-0 (types); the direct Rust API can start before |
| **FT-2** FakeBus faults (host) | 1 | FakeBus `Misroute` and partial register writes, tests for B5/A2 against the real backend's bus layer. **No change to the production HAL binary** | `chibio-hal` (`src/fake.rs`, `tests/faults.rs`) | — |
| **FT-3** testkit core | 1 | new crate `chibio-testkit`: `Scenario`, `Rig` trait, `InProcRig`, invariant checker V1–V10/V13, JSON report | `crates/chibio-testkit` (new), root `Cargo.toml` (member) | — (uses today's sim hooks; switches to schedules when FT-1 lands) |
| **FT-4** `chibioctl fault` / `sim snapshot` | 2 | CLI over the new admin calls | `chibioctl` | FT-0 |
| **FT-5a** scripts: thermostat + od_calibration | 2 | §2.1, §2.2 | `chibio-testkit/tests/scripts_thermo_cal.rs` | FT-3 |
| **FT-5b** scripts: cycle | 2 | §2.3 | `…/tests/scripts_cycle.rs` | FT-3 |
| **FT-5c** scripts: light, custom, interactions | 2 | §2.4–2.6 | `…/tests/scripts_misc.rs` | FT-3 |
| **FT-6** fault matrix + chaos (T1) | 2 | §3.1–3.4, `chaos` generator | `…/tests/faults.rs`, `…/tests/chaos.rs`, `chibio-testkit/src/chaos.rs` | FT-1, FT-3 |
| **FT-7** `StackRig` + lock-ups (T2) | 2 | process rig (from `full_stack.rs`; that file stays), signals, V11/V12, `lockups`, `stack-faults`, storage/clock | `chibio-testkit/src/stack.rs`, `…/tests/lockups.rs`, `…/tests/stack_faults.rs` | FT-0, FT-1, FT-3 |
| **FT-8** campaign runner + `strace` injector | 3 | bin `chibio-fault-campaign` (armv7); the `strace` driver (`src/strace.rs`: thread lookup by name, limits and H1 pre-checks of F1/F2 enforced in code, `timeout`, clean-up check; unit-tested on the host against `chibio-hal --backend sim` for the process handling, and against a small test binary doing I2C-like ioctls on a pty/regular fd for the injection itself); `deploy/fault-campaign.sh` (incl. the `strace` install step of §4.2); device scenario sets with heater classes enforced in code; dry run of every non-`strace` step on the sim (`device-sim`) | `chibio-testkit/src/bin/*`, `chibio-testkit/src/{device,strace}.rs`, `deploy/` | FT-7 |
| **FT-9** device campaign | 4 | install `strace` (§4.2 steps 1–6, disk space reported), HW-S0 overhead check, then `device-sim`, `device-h0`, `device-h1` `device-h2`; report in docs/measurements/ (new fault-campaign report) | device; docs | FT-8; one agent at a time on the device |
| **FT-fix-*** | any | one package per confirmed finding, in the owning crate / script | as found | triage |

FT-5a–c and FT-6 are the bulk of goal (1) and need no contract change: they
can start as soon as FT-3 exists. Only FT-0 changes shared contracts.

---

## 8. Proposed contract changes (need the user's sign-off)

With `strace` chosen for the hardware, the real HAL and its configuration
stay untouched; the contract changes serve only the simulator in T2.

1. **`chibio-api`: new module `fault`** — `FaultSpec { target: FaultTarget
   (Bus | Slot(Slot) | Device(DeviceId)), fault: FaultKind, schedule:
   Schedule }` with the sim kinds of §4.1; `FaultId`; `ActiveFault`;
   `SimSnapshot`.
2. **`HalAdmin`** (all **simulator only**, like `sim_set_od`; the real
   backend answers `InvalidArgument`):
   `fault_inject(&self, spec: FaultSpec) -> HalResult<FaultId>`,
   `fault_clear(&self, id: Option<FaultId>) -> HalResult<u32>`,
   `fault_list(&self) -> HalResult<Vec<ActiveFault>>`,
   `sim_snapshot(&self, device: &DeviceId) -> HalResult<SimSnapshot>`.
3. **`Backend` trait**: the same four with defaults returning `Unsupported`.
4. **RPC** (`HalService`, docs/design.md, RPC section, and docs/hal.md): the four calls.
5. **docs/hal.md**: new section "Fault injection on the device" = rules
   F1–F8 of §5.2 and the residual risks of §5.3; skill: a pointer to it and
   the `strace` install note. **docs/DEVELOPMENT.md**: `chibioctl fault …`,
   `chibioctl sim snapshot`, the campaign runner.
6. **Decided (not a contract):** scenario H2 (heater on up to ≈ 3 s at duty
   0.3 under an emulated jam) is approved by the user, under the conditions
   of F4.

No change to `HalHealth`, `ReactorControl`/`ControlService`, the scripts'
API or storage formats. Smaller alternative if even this is too much: keep
T2 to signals only and run every injected-fault scenario in T1 (direct
`SimBackend` calls) — then items 1–4 are not needed, at the cost of never
combining sim faults with real process boundaries.

---

## 9. Suspected weaknesses to confirm first (from reading the code)

These are hypotheses; each has a scenario above. None was changed.

| | Suspicion | Scenario |
|---|---|---|
| W1 | A stuck or low-reading IR sensor makes the thermostat heat fully; the HAL interlock only trips on good reads above the cut-off. Same in legacy. **Dropped (user, 2026-12-10): accepted as a known limitation; no new checks, since they add failure cases.** | — |
| W2 | **Resolved (user decision 2026-12-10).** `thermostat.rhai` calls `read_temperatures()` without `try`; when the whole call fails, runs fail, but a failed run is only a diagnostic ("last run failed"): the script stays active, is invoked again, and regulates again once the reads return | TH6, P2 15 s/45 s |
| W3 | A process stopped (SIGSTOP, or CPU-starved) while a handler runs may hit the handler deadline (an `every` handler's deadline is its period: 5 s for the cycle tick, 2 s for light) on SIGCONT and fail that run (only that run: the script stays active; a thread that cannot be cancelled within 30 s makes the process save and restart); deadlines are suspended only while *paused* | P1 3 s/15 s during a measurement; P6 |
| W4 | The watchdog gate checks executors and bus health, not the `hal-safety` thread. If that thread stalls (deadlock, not panic) TTLs and leases stop being enforced while the watchdog keeps the reactors powered. A heartbeat of the safety tick in `gate()` would close it | T1: needs a test hook to stall the safety thread (hal-core test only) |
| W5 | Unflushed record backlog is unbounded while the DB cannot be written; alerts flood (openissues) | D1 |
| W6 | Supervisor detection of a **stopped** HAL takes 30–90 s, and its SIGTERM stays pending on a stopped process (30 s more until SIGKILL); meanwhile every run is paused. Acceptable? A stopped HAL is already a power cut on hardware | P2 120 s |
| W7 | kill −9 of a reactor within 60 s after an activation loses the active set (checkpoint every 60 s). **Dropped (user, 2026-12-10): crashes are rare and recovery matters for long-running experiments; no extra checkpoint writes.** | — |
| W8 | Load-dependent timing failures in HAL tests (openissues) "may hide a real timing bug" | P6 on host and `device-sim` |
| W10 | After SIGCONT the HAL resumes toggling without `boot_wait` and without resetting its bookkeeping; the first transfers may be counted as failures or as a slot jam (§5.3 RR2) | P2 on T2 with the power model; HW-0 **Resolved by the same fix (hal.md 7.5, 7.7): an unpowered slot is no longer diagnosed as a bus jam, and every reactor, quarantined ones included, is re-initialised after the watchdog resumed; no manual re-admission exists any more (user decision 2026-12-10).** |
| W9 | The full-stack tests run the sim **without** the watchdog power model, so HAL-kill recovery has never been exercised with outputs really lost while the HAL was down (re-init + re-apply path, R3) | all P2 scenarios (T2 always enables it) **Resolved by the same fix (hal.md 7.5, 7.7): an unpowered slot is no longer diagnosed as a bus jam, and every reactor, quarantined ones included, is re-initialised after the watchdog resumed; no manual re-admission exists any more (user decision 2026-12-10).** |
