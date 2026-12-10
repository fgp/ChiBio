# Loose ends

Things that are relevant but not covered elsewhere in the docs, and not
clearly a bug (docs/openissues.md) or a planned enhancement (docs/todos.md).

## Thermostat convergence with the legacy gains
Measured on the device (docs/measurements/thermostat-convergence-2026-12-10.md,
M0 and M2, cold start to 35 °C, stirring 0.5): IR ≥ 34.5 °C after 6–7 min,
`thermalized` after 14.5 min (M2) and 18.5 min (M0), no oscillation, overshoot
≈ 0.1–0.2 °C, steady duty ≈ 0.13. The legacy PI gains (P 0.25, I 0.0005/s)
are close to a standard SIMC tuning for the fitted plant (≈ 70 °C per unit
duty, τ ≈ 2300 s, effective delay ≈ 30 s); the tightest reasonable tuning
would save about 2.5 min at twice the duty noise. Gains kept (user,
2026-12-10). The simulator is slower (see docs/openissues.md).

## Control deviations from legacy (post-merge review)
From the comparison of `app.py` on `master` with `scripts/std/*.rhai`, the
adapters and the HAL (docs/POSTMERGE-REVIEW.md, part 4, 2026-12-10). Each
entry is a difference in control output or records that has no documented
reason. Nothing was changed. Ordered by effect.

### 1. Pump 1 is not restarted every cycle when its rate is unchanged
* **Legacy:** `RegulateOD` calls `SetOutputOn(M,'Pump1',1)` every cycle
  (app.py:2051), which starts a new `PumpModulation` thread: the pump runs
  `63 s × rate` right after the regulation step, once per 60 s cycle, while
  the stirrer is off.
* **Ours:** `cycle.rhai:514` writes `pump1.rate` every cycle, but the adapter
  restarts the slow PWM only when the rate or period *changed*
  (`crates/chibio-control/src/adapters/mod.rs:1089`); otherwise it repeats on
  its own 63 s grid. (docs/SCRIPTING.md §4 says "Writing a new rate
  restarts the period at once (legacy)", which holds only for a different
  value.)
* **Effect:** with a constant rate (chemostat mode always; turbidostat while
  pump1 sits at the 0.02 clamp, e.g. after a zigzag rise) the inflow is
  60/63 of legacy's (−4.8 %), and the pulse drifts by 3 s per cycle through
  the cycle, so about every 20 cycles it falls into the settling and the OD
  measurement (stirrer off, laser reading). With a rate that changes every
  cycle (normal turbidostat) the behaviour is the same as legacy.

### 2. Zigzag starts with target 0 instead of 5.0
* **Legacy:** switching zigzag on sets `Zigzag.target = 5.0` and
  `SwitchPoint = cycles` (app.py:708-710): the culture first grows.
* **Ours:** `persist.zz_target = 0.0`, `zz_switch = 0`
  (`scripts/std/cycle.rhai:207-208`), and nothing sets them when
  `cycle.zigzag` is switched on. While the OD is inside the band neither
  branch of `zigzag_step` fires, the target stays 0 (→ 1e-6) and pump1 goes
  to its clamp.
* **Effect:** when zigzag is switched on with the OD inside
  `od_target ± zigzag_width`, ours first dilutes at the maximum rate down to
  `od_target − zigzag_width` and then rises; legacy rises first. After the
  first switch both behave alike. The growth-rate estimator's wait
  (`since > 5`) counts from cycle 0, not from the switch-on.

### 3. The growth-rate estimate starts at 0, legacy at 2.0
* **Legacy:** `GrowthRate.current` is initialised to its default 2.0 1/h
  (app.py:65, 323); the estimator (learning rate 0.05) moves from there.
* **Ours:** `cycle.growth_rate` has default 0.0 (`scripts/std/cycle.rhai:187`).
* **Effect:** for the first tens of estimator updates the value differs by up
  to 2 1/h (the difference decays as 0.95ⁿ). C2 and C3 compute their UV
  level from it, so their output differs in that phase. Which start value is
  better is open; 2.0 looks arbitrary, but it is what legacy does.

### 4. A level change on a running stirrer skips the spin-up
* **Legacy:** `SetOutputTarget` on a running output switches it off and on
  again (app.py:623-625), so the stirrer goes through the spin-up sequence
  at every change of its level.
* **Ours:** the HAL writes the new level directly when the stirrer is running
  (`crates/chibio-hal-core/src/ops.rs:248`); the spin-up runs only from
  standstill.
* **Effect:** none in the cycle (it always restarts from standstill). Manual
  changes and scripts that change `stir.level` between two non-zero values
  get no kick.

### 5. The light goes off after 60 s when the next cycle is late
* **Legacy:** the light stays on until the end of the cycle, however long
  (app.py:2293).
* **Ours:** `light.rhai` switches off at `cycle.started` or `MAX_ON_S = 60 s`
  after `cycle.measured`, whichever is first (`scripts/std/light.rhai:40, 77`).
* **Effect:** only when a cycle lasts longer than about 70 s (long pump-out
  in chemostat mode, `min_mix_s`): the light is then off for the rest.

### 6. Values legacy logged every cycle that we do not record
* **Legacy CSV** (app.py:1814-1855): the set-points of all LEDs, the laser
  and UV, `zigzag_target`, `media_vol`, `od_zero_setpoint`.
* **Ours:** `led_*.level`, `laser.level` and `uv.level` have `record: false`
  (`crates/chibio-control/src/adapters/vars.rs:114-143`); the zigzag target
  is in `persist` only (`scripts/std/cycle.rhai:413`); the volume and the OD
  zero are options/exports without `record`.
* **Effect:** an analysis that needs the light levels or the zigzag target
  over time cannot get them from the samples. `od_target` is recorded as
  the set-point also when `mode` is `off` (legacy: 0).

### 7. Legacy features without a counterpart
* `CharacteriseDevice` (app.py:1351-1404): spectra of every LED at 20 power
  levels, written to a file. Not ported; it could be a script.
* OD from `LEDF` / `LEDA` instead of the laser (app.py:1568-1625,
  1660-1700): not ported. Legacy's `initialise` fixes
  `OD.device = 'LASER650'`, so this was reachable only by editing the code.
* Pump 3 and 4: raw variables exist, no script uses them (documented in
  `cycle.rhai`).
