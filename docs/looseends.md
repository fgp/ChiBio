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
