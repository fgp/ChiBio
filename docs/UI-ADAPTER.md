# Chi.Bio OS — legacy UI adapter (WP 5.1)

`chibio-web` serves the old single-page UI (`templates/index.html`,
`static/HTMLScripts.js`) and reimplements the legacy Flask routes on top of
the new stack. It is **best effort** (REFACTORING.md §5.6): it keeps the
common workflow working and says here what it approximates or drops. The
lasting interface is `/api/v1` (documented in `crates/chibio-web/src/api.rs`);
the redesigned UI will use that.

All variable names in the tables below live in one place:
`crates/chibio-web/src/legacy_map.rs`. Names marked *(assumed)* are not fixed
by docs/SCRIPTING.md yet (the standard scripts are written in parallel); change
them in that file when the scripts settle. A missing variable never crashes
the adapter: reads show the legacy default, writes fail with a message in the
status terminal and a toast.

## How it works

* **Stateless except for UI niceties.** The adapter keeps, per process: the
  selected device (`UIDevice`, a slot), a status-terminal text per device, the
  remembered "target" of outputs that are off, the fluorescence (FP) settings
  and the last manual measurements. Everything else is read from the reactors
  on every poll. Restarting `chibio-web` loses only those niceties.
* **Slots map to devices.** The M0–M7 buttons select "the device in that slot
  now". `/…/<M>` with `0` means the selected device, `M3` means the device in
  M3 (REFACTORING.md §3.8). A device that disappears from the selected slot
  makes the UI fall back to the first occupied slot.
* **Polling.** `/getSysdata/` makes one supervisor call (`health`: reactor
  list with sockets, clock status, current experiment) and three concurrent
  calls on the selected reactor (`status`, `variables`, `history`), i.e. four
  RPCs per poll. Every HTTP handler holds a per-connection guard, so the
  32-in-flight RPC limit is never reached however many tabs poll.
* **Success is `204`**, as in the legacy code. **Failures are JSON**
  (`{"error": {"kind", "message", …}}`); `static/chibio-ui.js` shows them as
  toasts and the adapter also writes them to the status terminal, e.g.
  *"stir is controlled by script:cycle"* (`resource_busy`).

## UI additions (`static/chibio-ui.js`, loaded last; `Chibio` key of `/getSysdata/`)

| Addition | How |
|---|---|
| Clock banner "Device clock not confirmed since …; data timestamps are provisional" + **Confirm time** | shown while `Chibio.clock.trusted` is false; the dialog's field is pre-filled with the browser's `Date.now()` and keeps following the clock until edited; `POST /api/v1/time/confirm {now}` |
| **New experiment** dialog (name, plus time confirmation while the clock is unconfirmed) | `POST /api/v1/experiments {name, confirm_time?}` |
| Starting without an experiment | `/Experiment/1/…` answers `409 no_experiment`; the UI opens the dialog and starts the reactor after creation |
| **End experiment** (confirm) | `POST /api/v1/experiments/current/end` |
| Fault / paused / script-error / heater-lock / HAL-down banners | `Chibio.banners`, built from `ReactorStatus` and `SystemHealth` |
| "controlled by …" | the error toast and terminal line of a rejected manual write |

Without the `Chibio` key (the legacy Flask server) the script does nothing.

## Route mapping

`<M>` as above. `target` / `ON` are the legacy `sysData` fields.

| Legacy route | New behaviour |
|---|---|
| `GET /` | `templates/index.html` (the one `url_for` is now `/static/HTMLScripts.js`; `chibio-ui.js` added) |
| `GET /getSysdata/` | legacy shape built from status + variables + history (below) |
| `POST /changeDevice/<M>` | selects the slot; ignored if the slot is empty (as before) |
| `POST /scanDevices/<which>` | supervisor `rescan` (always all slots) |
| `POST /ClearTerminal/<M>` | clears the adapter's terminal lines and hides the current reactor alerts |
| `POST /SetOutputTarget/<item>/<M>/<value>` | value clamped to the legacy range; **raw outputs** (LEDs, UV, laser, stir, pumps): remembered, and written to the variable only if the output is on; **setpoints** (Thermostat, OD, Volume): written at once |
| `POST /SetOutputOn/<item>/<force>/<M>` | `force` 0 off / 1 on / 2 flip. Raw outputs: on writes the remembered target (legacy default if none), off writes 0 (ON = variable ≠ 0). Switches: see the item table |
| `POST /Direction/<item>/<M>` | flips the sign of a pump's remembered target and, if running, of `pumpN.rate` |
| `POST /GetSpectrum/<gain>/<M>` | `measure(Spectrum)` of all 11 bands, 255 steps, no illumination change (`xN` gain → `N`); shown in the spectrum table |
| `POST /MeasureTemp/<which>/<M>` | `measure(Temperatures)`; all three readings update (the legacy one read only `<which>`) |
| `POST /MeasureOD/<M>` | `measure(Od{n:1})`; shown as `OD.current` / `OD0.raw` until a newer variable value |
| `POST /MeasureFP/<M>` | `measure(Fp{…})` for each FP that is switched on; results shown until the script updates them |
| `POST /SetFPMeasurement/FPn/…` | toggles the adapter's FP setting (as legacy, one call switches on and off) and sets `cycle.fpN_*` options best-effort *(assumed)* |
| `POST /CalibrateOD/OD0/<M>/<raw>/<actual>` | `calibrate_od{actual_od: max(actual,0), raw}` (writes `od.zero`); other items: 404 |
| `POST /Experiment/1/<M>` | reactor `start()`; `409 no_experiment` if none (UI opens the create dialog) |
| `POST /Experiment/0/<M>` | reactor `stop()` |
| `POST /ExperimentReset` | **approximated:** `release_manual` for every raw resource (outputs go safe) and forget the adapter's state for the device. Does *not* end the experiment |
| `POST /SetCustom`, `/SetLightActuation`, `/CharacteriseDevice` | `501 unsupported` (toast) |

### Items (`legacy_map.rs`)

| Item | Variable | ON means |
|---|---|---|
| `LEDA`…`LEDI` | `led_a.level` … `led_i.level` | level ≠ 0 |
| `LEDV` (white; `ScaleFactor` from `led_v.scale`) | `led_v.level` | level ≠ 0 |
| `LASER650` / `UV` / `Stir` | `laser.level` / `uv.level` / `stir.level` | level ≠ 0 |
| `Pump1`…`Pump4` | `pump1.rate` … `pump4.rate` (signed) | rate ≠ 0 |
| `Thermostat` | `thermostat.target` | `thermostat.enabled == true` |
| `OD` (turbidostat) | `cycle.od_target`; `OD.current` = `cycle.od` | `cycle.mode == "turbidostat"` (off = `"off"`) |
| `Volume` | `cycle.volume_ml` | — |
| `Zigzag` | — | `cycle.zigzag == true` *(assumed)*; `GrowthRate` = `cycle.growth_rate` *(assumed)* |
| `ThermometerInternal/External/IR` | `temp.internal/external/ir` | — |
| `OD0` | `od.zero` (target), `od.raw` (raw), `od.cal_a/b` | — |

Manual writes go through the `manual` owner: a resource owned by a script
(e.g. `stir`, `pump1`, `pump2` by `cycle`, `heater` by `thermostat` while a
run is active) answers `resource_busy`. Setpoints above the HAL's safety cap
(35 °C in the test profile) answer `out_of_range`.

### `/getSysdata/` history columns

`time.record` is `t_exp` in seconds (the JS divides by 3600). Columns come
from the recorded variables (`history(names)`; missing values are 0):
`OD.record` ← `cycle.od`, `OD.targetrecord` ← `cycle.od_target`,
`Thermostat.record` ← `thermostat.target`, `Thermometer*.record` ← `temp.*`,
`Pump1..4.record` ← `pumpN.rate`, `GrowthRate.record` ← `cycle.growth_rate`,
`FPn.BaseRecord/Emit1Record/Emit2Record` ← `cycle.fpN_base/_emit1/_emit2`
*(assumed)*. Tentative timestamps already carry known clock corrections.

## Approximated or missing legacy features

* **Terminal** shows the adapter's own lines (errors, start/stop) and the
  reactor's current alerts, not a log of every action.
* **`OD.Measuring` is always 0**: the LED buttons are never greyed out while
  the cycle script measures (it darkens the other LEDs itself).
* **ON of a raw output is derived** from the variable, so "on at target 0"
  does not exist, and a remembered target is lost when `chibio-web` restarts
  (or on `ExperimentReset`).
* **`Thermostat` ON** is the script's `enabled` export, not a separate
  thread: it only has an effect while the run is active.
* **Heat** is not exposed (the legacy UI had no heater button either).
* **Reset** does not wipe data; use *New experiment* / *End experiment*.
* **Scan** always rescans all slots.
* **MeasureTemp** refreshes all three thermometers.
* **Not available:** custom programs (`SetCustom`; write a script), light
  actuation / optogenetics (`SetLightActuation`; needs a `light.rhai`
  mapping), characterisation (`CharacteriseDevice`; it was a stub), Chemostat
  and `Integral`/`last` thermostat internals in the JSON (constants), the
  `biofilm` table, the `AS7341.channels`/`current` raw ADC fields (zeros),
  `Experiment.cycles` (0), and the CSV filenames of the legacy software (use
  `GET /api/v1/experiments/current/export.csv?device=<id>`).
* **Fluorescence settings** are web-process state; the run only measures FPs
  if the cycle script declares matching `cycle.fpN_*` options.
* **Several browsers** share one selected device (as in the legacy UI).
* The page still loads jQuery, Bootstrap and Google Charts from CDNs (needs
  internet in the browser, as before).
