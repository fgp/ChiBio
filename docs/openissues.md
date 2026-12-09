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
