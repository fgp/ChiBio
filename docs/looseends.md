# Loose ends

Things that are relevant but not covered elsewhere in the docs, and not
clearly a bug (docs/openissues.md) or a planned enhancement (docs/todos.md).

## Thermostat convergence is slow with the legacy gains
With the legacy PI constants (P 0.25, integral 0.0005/s) the thermostat
converges slowly: P alone leaves an offset of about 1.6 °C at 35 °C (25 °C
ambient), which only the slow integral (time constant about 500 s) removes,
on top of the plant's lag. In the simulator a cold start reaches 34.4 °C at
10 min, 34.8 °C at 20 min and 35.0 °C at about 35 min; `thermostat.thermalized`
(0.5 °C for 300 s) becomes true after about 20 min, so `od_calibration` waits
that long. Not yet measured on the device. The gains are kept for now (user,
2026-12-10); revisit if the convergence is too slow in practice.
