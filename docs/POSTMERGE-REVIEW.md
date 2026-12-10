# Post-merge review (2026-12-10)

Review of branch `rust` at 8c622b4, after the new web UI was merged. Host
only; the device was not touched. Work is on `rust-wp-postmerge-review`.

Four parts: the web UI's design (1), logic that does not belong in the UI
(2), unnecessary backend code (3), and the control behaviour compared with
legacy `app.py` on `master` (4, the most important).

**Result**

* Part 4: the control algorithms match legacy. Seven deviations have no
  documented reason; the two that change what a culture gets are **pump 1's
  dosing at a constant rate** (4.8 % less inflow than legacy in chemostat
  mode, and the pulse drifts into the OD measurement) and the **zigzag start
  target** (first leg inverted). All seven are in docs/looseends.md.
* Part 1: one bug that broke live data was fixed (the update stream did not
  restart at a new experiment). The structure is sound. Open: four UI bugs
  (docs/openissues.md) and some duplication (docs/todos.md).
* Part 2: the chibio-web server holds no business logic. The browser code
  has three script-specific places (charts, overview, Calibration tab) that
  need a backend extension to remove; three small derivations were removed.
* Part 3: six pieces of dead code and eight stale comments were removed; the
  larger simplifications are listed in docs/todos.md.

How it was checked: parts 1–3 by reading the code (two read-only reviewer
agents, findings spot-checked against the source before use); the UI was not
run in a browser. Part 4 by reading `app.py` in full against the scripts,
the adapters and the HAL operations. The I2C-level sequences were not
compared again: the golden-trace tests (`crates/chibio-hal/tests/golden.rs`)
cover them.

---

## 1. UI design (web/, crates/chibio-web)

**Sound.** One signal store fed by one SSE stream, pages that read signals
and call a thin `api.js`; no build step. The server is an RPC forwarder with
a shared poller and per-connection manual sessions, and does not open the
database. Controllers and Setup are driven by the library and the variable
metadata; refusals show the backend's own messages. Every endpoint the UI
calls exists, and the variable names it uses exist in the scripts and
adapters.

**Fixed**

* **The live updates did not restart at a new experiment.** The reactor's
  `variable_updates` never returns a `last_seq` below `after_seq`
  (`crates/chibio-control/src/coordinator/control.rs`), and `seq` starts
  again in a new experiment's database, so the poller's test
  `u.last_seq < p.last_seq` never fired: after End + New with a browser
  open, the old experiment's values stayed in charts and sparklines until
  the new `seq` passed the old one. The test passed because the fake
  reactor answered differently from the real one. Now the poller restarts
  the updates when the reactor's experiment folder changes
  (`crates/chibio-web/src/stream.rs`, `poll_reactor`), and the fake answers
  like the real reactor. One gap remains (docs/openissues.md); the clean fix
  is a stream id in `VariableUpdates` (docs/todos.md).
* The heater lock's reason was never shown: `system.js` tested for a string,
  `HeaterLock` is a struct. It now shows `reason.kind`.
* Dead code removed: `lastMessageAt`, `varsVersion`, `lastSeq`, `t_exp_at`
  in `store.js`; the segment hook in `chart.js` (rows never carried a
  segment, so it never drew).

**Open bugs** (docs/openissues.md): a failed history load is not retried;
the overview shows default values as measurements; `od_calibration.stir_level`,
`pumpN.period` and `led_v.scale` cannot be set anywhere; a hook is called
inside a dialog body function.

**Usability and maintenance** (docs/todos.md): alerts and the heater lock
are not on the reactor page; there is no stale-connection indicator;
duplicated widgets and helpers; a circular import; the whole app re-renders
every second; ten HTTP routes nobody uses; docs/UI-REDESIGN.md names
endpoints and files that were built differently.

## 2. Logic in the UI

The server side is clean except one call: `stream.rs` asks `records` for
`last_seq` (it reads no record content). Todo, together with the stream id.

**Removed (small)**

* `tExpNow` (`store.js`) extrapolated experiment time only in the run states
  `joined` and `paused`: a rule about when experiment time runs. It now
  returns the backend's value, which the `clock` event refreshes every tick.
* The calibration panel computed `IR − target` (`calibration.js`).

**Bigger, need a backend extension** (docs/todos.md)

| Where | What the UI knows | Proposed extension |
|---|---|---|
| `reactor/dashboard.js`, `pages/overview.js` | the names `cycle.od`, `cycle.od_target`, `cycle.growth_rate`, `cycle.pump1/2`, `thermostat.target`, `od_calibration.status`; custom scripts are never charted | chart / overview hints in `VarMeta`, also for `record()` keys |
| `reactor/calibration.js`, `reactor/controllers.js:128` | the `od_calibration` script: names, the status `waiting_temperature`, `thermostat.thermalized`, "the cycle refuses to start uncalibrated" | generic panel for that script, or a layout declared by the script |
| `states.js` `isActive` | "on" = not inactive / failed / loaded | `ScriptStatus.active` |
| `reactor/manual.js` All off | loops releases, derives what is held from owners; stir 0.5, LED / band / gain lists, "about 10 s" | `release_manual_all(session)`; measurement options and TTL from the backend |
| `main.js`, `overview.js`, `system.js` | three summaries of HAL, run and script states | a `problems` list in `SystemHealth` |

Not violations: the Setup preselection (from the library), validation (the
backend's `validate`), the owner display, joining history and updates by
`seq` (the B9 protocol).

## 3. Backend: unnecessary code

**Removed** (clippy clean, tests below)

* `Store::unsubscribe` and `HookId` (one test used them; `subscribe` now
  returns nothing), `Store::version` (no caller).
* `VarMeta::violation` (`chibio-api`, no caller; the store checks itself).
* `Coordinator::record_manual` (one-line wrapper, one caller) and
  `checkpoint_json` (same) inlined.
* `chibio-store-read`'s `MAX_NAMES` / `MAX_POINTS` now take their values
  from `chibio_api::control::HISTORY_MAX_*` (the API constants were only
  mentioned in doc comments; the enforced limits were a second pair).
* Stale comments: the event `od_calibrated`, `SELF_TICK`, "once a minute"
  (the tick is 15 min), "schema 2 / schema-1 database", `history_range` "is
  only used from here", "under the table lock".

**Status of docs/UI-BACKEND-REVIEW.md.** Minor 1, 3, 5 and 6 are fixed; 2,
7 and 11 are still there; 4, 8, 9, 10 were not re-checked. All nine
simplification candidates are still there. They and eleven more are in
docs/todos.md ("Backend simplifications"); the largest are the full scan in
`open_existing`, the triple compile at a join, the file-era checkpoint
structure, and the current-experiment pointer file with the `Io` layer that
serves it.

**Control scripts and device handling: invented checks.** The candidates
found are all documented decisions, so nothing was removed and nothing is
listed as a deviation: the thermostat's blind mode and `thermalized`
(docs/SCRIPTING.md §11, decided in docs/EVENTS-UIBACKEND-REVIEW.md A3; B2
needs `thermalized`), the cycle's `min_mix_s` and "the previous cycle has
ended" conditions (docs/SCRIPT-SLEEPS.md D4), `max_dose_s` in C5 / C6 (the
HAL's `max_pulse`), `exclusive_optics` (REFACTORING.md, measurements), the dt-unknown
rule after a resume (`cycle.rhai` header). Of these, `min_mix_s` (default
20 s) is the one that changes timing against legacy: in chemostat mode with
`chemostat_p1` above about 0.1 the cycle gets longer than 60 s where
legacy's stayed at 60 s up to about 0.18.

## 4. Control logic compared with legacy

Compared: `Thermostat`, `RegulateOD`, `Zigzag`, `PumpModulation`,
`SetOutput` (stirrer, LEDs, LEDV, laser), `MeasureOD`, `MeasureFP`,
`MeasureTemp`, `GetLight` / `AS7341Read`, `runExperiment`,
`LightActuation`, `CustomProgram` C1–C6, `CalibrateOD`, `csvData`.

### Matches legacy

* **Thermostat** (`thermostat.rhai`): 30 s period, first run at once; P 0.25
  inside ±2 °C and 0.5 outside; I 0.0005/s inside the band only, reset on a
  set-point jump above 2 °C, clamped to [0, 1]; MPC 2.5 × (IR − external) ×
  pump 1 rate, off when the external reading is 0; duty clamped to [0, 1].
  `pump1.rate` equals legacy's `Pump1.target × ON × OD.ON` (signed, 0 when
  the regulation is off).
* **OD regulation** (`regulate_od`): no pumping in cycles 1–2; the growth
  term, both integrators with their thresholds, the 0.7 gain near the
  set-point, the 0.04 jump rule, the clamp to [0, 0.02], the chemostat
  override after the clamp, pump 2 = 4 × pump 1 + 0.07, the flush 0.25
  every fifth cycle, and the `pastpumping` rule with its quirk (nine
  records, the newest left out).
* **Zigzag** (`zigzag_step`): both switching conditions, the 5.0 target,
  centre − 1.5 × width, the estimator and its conditions; the target is
  swapped only for the regulation step.
* **Cycle sequence**: stirrer off, 5 s, four laser readings 0.25 s apart
  (laser 0.5 × 0.303, gain 1, 255 steps, CLEAR), each converted and the ODs
  averaged; temperatures; FP1–3 (LED 0.1, ratio to base, raw if base is 0,
  band OFF gives 0); regulation; light on; custom program; pump-out for
  63 s × rate; 0.5 s; stirrer on with the spin-up 1.0 / 1.5 s, 0.5 / 0.75 s
  above 0.4, 0.7 / 0.75 s above 0.8; next cycle 60 s after the start.
* **Light**: on after the regulation, off at the next cycle's start.
* **C1–C6**: the control laws, the 30 s LED shares, the dose schedule
  (`t % 300 == 2`, doubling, below 30 s as 30 s at lower power), C5 / C6
  after the pump-out.
* **HAL**: integration wait (steps + 1) × 2.8 ms + 0.2 s, one retry with a
  power cycle, IR readings above 100 °C replaced by the previous one, LEDV
  mixing with scale 0.4, pump and PWM writes (golden traces).

### Deviations with a documented, accepted reason

| Deviation | Reason |
|---|---|
| Thermostat: blind mode (decaying integral) without a usable IR reading; legacy regulated on the stale value or exited after 10 bus errors | design: the HAL handles faults, no process exit; decided (EVENTS-UIBACKEND-REVIEW A3) |
| Thermostat and cycle run only inside an experiment, as scripts; on/off is the activation | script system |
| OD calibration is a script that waits for the temperature and for settled readings, refuses a zero outside 0–100000 (legacy clamped), and the cycle refuses to start uncalibrated (legacy used 65000) | decided (UI-BACKEND B2) |
| A failed measurement skips the regulation and stops pump 1; legacy went on with raw = 1 (OD ≈ 14, pump at its clamp) | legacy bug |
| Time between measurements unknown (first cycle, resume) or above three periods: pump 1 = 0 for that cycle | design: resume after downtime |
| Growth estimate scaled with the real dt instead of a fixed 60 s | legacy oversight; same at 60 s |
| Pump 2 as one HAL-timed run; next cycle only after the pump-out has ended and `min_mix_s` of stirring | script system (no sleep); `min_mix_s` decided (SCRIPT-SLEEPS D4) |
| Measurements switch other lights off (`exclusive_optics`) | design (REFACTORING.md: measurements are atomic) |
| Light level and LED choice are options of `light` (legacy: the LED's own target); LEDH / LEDI / LEDV not offered | script system (ownership); documented in `light.rhai` |
| C5 / C6 dose capped at `max_dose_s` (3600 s) | HAL limit `max_pulse`; legacy's dose doubled without bound |
| C3 / C4 exponent limited | legacy `OverflowError` |
| `volume_ml` minimum 1; `pastpumping` with a short history | legacy crashes |
| Interlock reads every 2 s while heating, heater TTL, cut-off | design (SAFETY.md) |

### Deviations without a documented reason

In docs/looseends.md, "Control deviations from legacy (post-merge review)",
each with legacy's behaviour, ours, the effect and file references:

1. **Pump 1 is not restarted every cycle when its rate is unchanged.**
   Chemostat mode, and turbidostat at the 0.02 clamp: 60/63 of legacy's
   inflow, and the pulse drifts through the cycle into the settling and the
   OD measurement about every 20 cycles.
2. **Zigzag starts with target 0 instead of 5.0.** Switched on inside the
   band, ours first dilutes at the maximum rate; legacy first grows.
3. **The growth-rate estimate starts at 0, legacy at 2.0.** Affects the
   first tens of updates, and C2 / C3 through it.
4. A level change on a running stirrer skips the spin-up (no effect in the
   cycle).
5. The light goes off 60 s after the measurement when the next cycle is
   late.
6. LED, laser and UV levels, the zigzag target, the volume and the OD zero
   are not recorded per cycle.
7. Not ported: `CharacteriseDevice`; OD from LEDF / LEDA (dead in legacy
   without a code edit); pumps 3 and 4 in any script.

## Changes on this branch

* `crates/chibio-web/src/stream.rs`, `tests/stream.rs`, `tests/common/mod.rs`:
  updates restart at a new experiment.
* `web/app/store.js`, `reactor/chart.js`, `reactor/dashboard.js`,
  `reactor/calibration.js`, `pages/system.js`: the removals and the heater
  lock reason above.
* `crates/chibio-control/src/store/mod.rs` (+ `tests.rs`),
  `coordinator/control.rs`, `chibio-api/src/vars.rs`,
  `chibio-store-read/src/{checkpoint,history}.rs`: dead code.
* Comments in `coordinator/{mod,manual}.rs`, `storage/{history,experiment}.rs`,
  `storage/db/mod.rs`, `chibio-store-read/src/{read,history}.rs`.
* docs/looseends.md, docs/todos.md, docs/openissues.md, this file.

Contract crate `chibio-api`: only the unused `VarMeta::violation` was
removed. No control behaviour was changed.

## Tests

`cargo clippy --workspace --all-targets -- -D warnings` and
`cargo test --workspace` on the host, with all code changes in place: clippy
clean; 568 tests passed, 0 failed, 2 ignored. Nothing ran on the device. The
JavaScript changes were not run in a browser (there is no JS test suite and
no `node` on the host); they are deletions and one changed expression.
