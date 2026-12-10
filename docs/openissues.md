# Open issues

Suspected problems or bugs in the current code that are not fixed yet.
Enhancements go to docs/todos.md.

## Simulator heater is 2.5–3× weaker than the device
The simulated reactor needs a duty of about 0.4 to hold 35 °C; the device
needs about 0.13 (docs/measurements/thermostat-convergence-2026-12-10.md).
So the simulator's thermostat converges much more slowly (thermalized after
~20 min instead of 14–18) and leaves a larger P offset. Its heater gain
should be about 65–75 °C per unit duty.

## External temperature reads about 40 °C
On M0 and M2 the external temperature read 39.6–40.1 °C throughout the
thermostat test (room ≈ 26 °C). Either the sensor or its conversion is
wrong, or it measures something other than ambient. It feeds the
thermostat's pump feed-forward term (MPC), so it matters when pumping.
Compare with legacy on `master`.

## M0's IR sensor is noisy
±1 °C single-reading jumps during the ramp and ≈ 0.6 °C spikes at steady
state, not flagged as glitches by the HAL. `thermostat.thermalized` is being
made robust against them (IIR-smoothed temperature); the control loop still
sees them (duty jitter ≈ 0.04). Check whether the HAL's IR glitch detection
should catch them, or whether it is hardware.

## chibioctl: `--json reactor <dev> vars --prefix` ignores the prefix
Without `--json` the filter works.

## chibioctl: `reactors` lags after `experiment end`
For a few seconds after `experiment end`, `chibioctl reactors` still shows
the reactors as "joined" while `reactor status` already says idle.

## Load-dependent test hangs
Under heavy host load (load ≈ 18), hal-core's `completions` test
`wait_events_times_out_empty` hung for over 20 minutes; `faults_scan` and
`jam_escalation…` failed on timing assertions. They pass when run alone. A
test that can hang that long under load may hide a real timing bug.

## Web UI: a failed history load is not retried
`web/app/reactor/dashboard.js:86-110`: after an error `hist` is
`{error: true}`, so `needLoad` stays false until the range or the updates
epoch changes; the charts stay empty. (Post-merge review, 2026-12-10.)

## Web UI: overview shows defaults as measurements
`web/app/pages/overview.js:35-49`: exports are never null (default 0), so
"No measurements yet" cannot appear, and OD 0.000 / growth rate 0.000 show
before the first cycle and while zigzag is off. Use
`vars[name].updated == null`. (Post-merge review, 2026-12-10.)

## Web UI: some settings cannot be set anywhere
`od_calibration.stir_level` (the Controllers panel hides that script,
`web/app/reactor/controllers.js:128`; `web/app/reactor/calibration.js:21`
lists four of its five options), `pumpN.period` and `led_v.scale`.
(Post-merge review, 2026-12-10.)

## Web UI: hook inside a dialog body function
`web/app/main.js:43-44`: `confirmTimeDialog`'s body calls `useTicker` and
runs inside `Dialogs` (`web/app/ui.js:67`) after an early return, so the
hook count of `Dialogs` varies and the 1 s interval probably survives the
dialog. Make the body a component, as `NewExperimentForm` is. Found by
reading; not reproduced in a browser. (Post-merge review, 2026-12-10.)

## chibio-web: a new experiment during a failed status poll is missed
The poller restarts the updates when the experiment folder in a reactor's
status changes (`crates/chibio-web/src/stream.rs`, `poll_reactor`). If the
status call failed on the tick before, there is no folder to compare with,
and the old experiment's updates stay until the new `seq` passes the old
one. Needs the stream id in `VariableUpdates` (docs/todos.md).
(Post-merge review, 2026-12-10.)

## Still open from docs/UI-BACKEND-REVIEW.md
Minor 2 (memory tail capped at 1000, the unflushed backlog not,
`crates/chibio-control/src/coordinator/sink.rs:258`) and 11 (a persisting
database error floods the alerts,
`crates/chibio-control/src/coordinator/mod.rs:1642`); 4, 8, 9 and 10 were
not re-checked. (Post-merge review, 2026-12-10.)

## A reactor crash rolls back the last minute of user actions
Found in docs/DEVICE-TEST-2026-12-10.md (problem 1). API writes and
(de)activations only mark the checkpoint dirty; a crash resumes from the
last commit (≤ 60 s). On the device a deactivated `cycle` was active again
after a `kill -9` 5 s later, and a `cycle.stir_on = false` was undone. For
the thermostat or a pumping cycle this is a safety issue. Proposal (STATE.md
§5.3, needs sign-off): commit at once after every API write, activation,
deactivation and all-off.

## `od_calibration` does not settle with its defaults on the device
With stirring 0.5 between readings and `rel_tol` 0.003 the raw readings
vary by ± 4 % (standard error 0.9 %): it never settles and keeps stirring.
Without stirring it settles in 2–4 min. Settle time / default tolerance to
be decided against legacy and a real medium vial
(docs/DEVICE-TEST-2026-12-10.md problem 2).

## The web API accepts manual heater writes
`PUT /api/v2/reactors/{id}/manual/heater.duty` is accepted at any duty
while the page is open (the UI has no heater control, `chibioctl` refuses
it); only the HAL's over-temperature cut-off limits it. Refuse manual
heater/UV writes or give them a short TTL
(docs/DEVICE-TEST-2026-12-10.md problem 3).

## `cycle.stir_on` acts only with the next cycle
Switching stirring off keeps it running until the next cycle start (up to
~55 s); switching it on waits for the next pump-out. Legacy acted at once.
