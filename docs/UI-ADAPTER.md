# Chi.Bio OS — legacy UI adapter (WP 5.1, aligned with the std scripts in 5.1b)

`chibio-web` serves the old single-page UI (`templates/index.html`,
`static/HTMLScripts.js`) and reimplements the legacy Flask routes on top of
the new stack. It is **best effort** (REFACTORING.md §5.6): it keeps the
common workflow working and says here what it approximates or drops. The
lasting interface is `/api/v1` (documented in `crates/chibio-web/src/api.rs`);
the redesigned UI will use that.

All variable names in the tables below live in one place:
`crates/chibio-web/src/legacy_map.rs`, and they are the **real** names of
`scripts/std/*.rhai` (docs/SCRIPTING.md §11) and of the raw resources.
`crates/chibio-web/tests/std_vars.rs` loads those scripts with the real
`ScriptHost` and asserts that every variable the map references exists, has a
compatible type and is writable where the adapter writes it (plus: item ranges
fit the variables' `min`/`max`, `ON` defaults match the script defaults, the
light script knows the LEDs offered, history columns are recorded keys). A
rename in a script therefore breaks the build; when it does, edit
`legacy_map.rs` (and add new names to its `refs()` list).

A missing variable never crashes the adapter: reads show the legacy default,
writes fail with a message in the status terminal and a toast.

## Option or export?

The cycle script's user parameters are **options** (`cycle.mode`,
`cycle.volume_ml`, `cycle.stir_on`/`stir_level`, `cycle.pumpN_direction`,
`cycle.zigzag`, `cycle.fpN_*`, …): writable at any time, not by the script.
Its outputs are **exports** (`cycle.od`, `cycle.growth_rate`,
`cycle.fpN_base/emit1/emit2`, `cycle.cycles`) and are read only, except the
writable `cycle.od_target`, `thermostat.target` and `thermostat.enabled`. Raw
resources (`led_a.level`, `pump3.rate`, …) are manual control: they answer
`resource_busy` ("controlled by script:cycle") while a script owns them.

## How it works

* **Stateless except for UI niceties.** The adapter keeps, per process: the
  selected device (`UIDevice`, a slot), a status-terminal text per device, the
  remembered "target" of raw outputs that are off, the last manual
  measurements, the last light LED, and fallback FP settings for a reactor
  without the cycle script. Everything else is read from the reactors on every
  poll (the FP settings and all `cycle` options come from the variables).
  Restarting `chibio-web` loses only those niceties.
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
  *"pump1 is controlled by script:cycle"* (`resource_busy`).

### Before the first start: pending values

The scripts are loaded at the **first start of a run in an experiment**; before
that `cycle.*`, `thermostat.*`, `light.*`, `cN.*` do not exist as variables,
yet the legacy UI lets the user set everything first. The adapter handles this
with the run configuration (`ReactorStatus.run_config`, `configure`):

* A write to a script variable that does not exist yet becomes an
  `initial_values` entry of the run configuration (one `configure` per
  request), which the first start applies and validates.
* Reads show those pending values, or the script default (`default_on` in the
  map for the ON flags) when none was set.
* The scripts attached are the configuration's (`thermostat` + `cycle` by
  default). `Chibio.scripts` lists them with their sources.
* After the first start the scripts are fixed (`invalid_state`, shown as a
  toast), but every option/export is written directly.
* A pending value the script rejects only fails at the start (the start
  leaves nothing behind, so it can be corrected and started again).

## UI additions (`static/chibio-ui.js`, loaded last; `Chibio` key of `/getSysdata/`)

| Addition | How |
|---|---|
| Clock banner "Device clock not confirmed since …; data timestamps are provisional" + **Confirm time** | shown while `Chibio.clock.trusted` is false; the dialog's field is pre-filled with the browser's `Date.now()` and keeps following the clock until edited; `POST /api/v1/time/confirm {now}` |
| **New experiment** dialog (name, plus time confirmation while the clock is unconfirmed) | `POST /api/v1/experiments {name, confirm_time?}` |
| Starting without an experiment | `/Experiment/1/…` answers `409 no_experiment`; the UI opens the dialog and starts the reactor after creation |
| **Starting with an unconfirmed clock** (first start of a run) | `/Experiment/1/…` answers `409 clock_unconfirmed`; the UI shows the **Confirm time** dialog, then repeats the start |
| **End experiment** (confirm) | `POST /api/v1/experiments/current/end` |
| Banners (`Chibio.banners`, from `ReactorStatus` and `SystemHealth`) | HAL down, reactor process unreachable / restarting / stopped, device faulted / absent, heater lock, **`RunState::Paused { reason }`** (warning), `Idle { error }` (could not resume), **`WaitingForReactor`** (info, "resumes by itself" if a resume is pending), **`Stopping`** (info), script failed / failing with line and column, and **`status.alerts`**: the newest 3 not hidden by *Clear terminal*, as "Alert: …" |
| `Chibio.reactor` | `run_state`, `joined`, `paused`, `t_tentative` |
| `Chibio.scripts` | the run configuration's scripts: `name`, `source` (`library:std/cycle.rhai` or `inline`; the reactor snapshots them at the first start), `state` |
| "controlled by …" | the error toast and terminal line of a rejected manual write |

`Experiment.ON` is 1 for `Running` and `Paused` (the run is active; paused runs
resume by themselves). Without the `Chibio` key (the legacy Flask server) the
script does nothing.

## Route mapping

`<M>` as above. `target` / `ON` are the legacy `sysData` fields.

| Legacy route | New behaviour |
|---|---|
| `GET /` | `templates/index.html` (the one `url_for` is now `/static/HTMLScripts.js`; `chibio-ui.js` added) |
| `GET /getSysdata/` | legacy shape built from status + variables + history (below) |
| `POST /changeDevice/<M>` | selects the slot; ignored if the slot is empty (as before) |
| `POST /scanDevices/<which>` | supervisor `rescan` (always all slots) |
| `POST /ClearTerminal/<M>` | clears the adapter's terminal lines and hides the current reactor alerts |
| `POST /SetOutputTarget/<item>/<M>/<value>` | value clamped to the legacy range; **raw outputs** (LEDs, UV, laser, pumps): remembered, and written to the variable only if the output is on; **options / setpoints** (Stir, Thermostat, OD, Volume): written at once |
| `POST /SetOutputOn/<item>/<force>/<M>` | `force` 0 off / 1 on / 2 flip. Raw outputs: on writes the remembered target (legacy default if none), off writes 0 (ON = variable ≠ 0). Switches: see the item table |
| `POST /Direction/<item>/<M>` | Pump1 / Pump2: flips `cycle.pumpN_direction` (±1 option). Pump3 / 4: flips the sign of the remembered target and, if running, of `pumpN.rate` |
| `POST /GetSpectrum/<gain>/<M>` | `measure(Spectrum)` of all 11 bands, 255 steps, no illumination change (`xN` gain → `N`); shown in the spectrum table |
| `POST /MeasureTemp/<which>/<M>` | `measure(Temperatures)`; all three readings update (the legacy one read only `<which>`) |
| `POST /MeasureOD/<M>` | `measure(Od{n:1})`; shown as `OD.current` / `OD0.raw` until a newer variable value |
| `POST /MeasureFP/<M>` | `measure(Fp{…})` for each FP whose `cycle.fpN_enabled` is on (settings from the options); results shown until the script updates `cycle.fpN_*` |
| `POST /SetFPMeasurement/FPn/<led>/<base>/<e1>/<e2>/<gain>` | toggles (as legacy: one call switches on and off) `cycle.fpN_enabled`; when switching on also `fpN_led`, `fpN_base_band`, `fpN_emit1_band`, `fpN_emit2_band` (`OFF` = unused) and `fpN_gain` (`x10` → 10) |
| `POST /CalibrateOD/OD0/<M>/<raw>/<actual>` | `calibrate_od{actual_od: max(actual,0), raw}` (writes `od.zero`); other items: 404 |
| `POST /Experiment/1/<M>` | reactor `start()`; `409 no_experiment` / `409 clock_unconfirmed` make the UI prompt and retry |
| `POST /Experiment/0/<M>` | reactor `stop()` |
| `POST /ExperimentReset` | **approximated:** `release_manual` for every raw resource (outputs go safe) and forget the adapter's state for the device. Does *not* end the experiment |
| `POST /SetLightActuation/<Excite>` | see *Light actuation* |
| `POST /SetCustom/<Program>/<Status>` | see *Custom programs* |
| `POST /CharacteriseDevice/…` | `501 unsupported` (toast; it was a stub in the legacy software) |

### Items (`legacy_map.rs`)

| Item | Variable (type) | ON means |
|---|---|---|
| `LEDA`…`LEDI` | `led_a.level` … `led_i.level` (raw) | level ≠ 0 |
| `LEDV` (white; `ScaleFactor` from `led_v.scale`) | `led_v.level` | level ≠ 0 |
| `LASER650` / `UV` | `laser.level` / `uv.level` | level ≠ 0 |
| `Stir` | target `cycle.stir_level`, ON `cycle.stir_on` (options; applied at the end of the next cycle). Without the cycle script: raw `stir.level` | `stir_on` (default on) |
| `Pump1`, `Pump2` | `pump1.rate`, `pump2.rate` (raw, signed; owned by `cycle` during a run → `resource_busy`), direction option `cycle.pump1_direction` / `pump2_direction` | rate ≠ 0 |
| `Pump3`, `Pump4` | `pump3.rate`, `pump4.rate` (raw, signed) | rate ≠ 0 |
| `Thermostat` | `thermostat.target` (export, writable) | `thermostat.enabled` (export, writable bool; default on) |
| `OD` (turbidostat) | target `cycle.od_target` (export, writable); `OD.current` = `cycle.od` | `cycle.mode` (option) is `"turbidostat"` (off = `"off"`; default on) |
| `Volume` | `cycle.volume_ml` (option, 1–50 ml) | — |
| `Zigzag` | `Zig` = `cycle.zigzag_width` | `cycle.zigzag` (option bool) |
| `GrowthRate` | `cycle.growth_rate` (export) | — |
| `Chemostat` (display only) | `p1` = `cycle.chemostat_p1` | `cycle.mode == "chemostat"` |
| `ThermometerInternal/External/IR` | `temp.internal/external/ir` | — |
| `OD0` | `od.zero` (target), `od.raw` (raw), `od.cal_a/b` | — |
| `FP1`…`FP3` | `cycle.fpN_enabled/led/base_band/emit1_band/emit2_band/gain` (options); `Base/Emit1/Emit2` = `cycle.fpN_base/emit1/emit2` (exports) | `fpN_enabled` |
| `Experiment.cycles` | `cycle.cycles` (export) | — |

Setpoints above the HAL's safety cap (35 °C in the test profile) answer
`out_of_range`.

### Light actuation (`/SetLightActuation/<Excite>`, `std/light.rhai`)

`Excite` must be one of `LEDA`…`LEDG` or `LASER650` (what `light.rhai` can
drive; other values: `400`). The legacy `Light.ON` = the `light` script is
attached **and** `light.enabled` is true; `Light.Excite` = `light.led`;
`Light.target` = `light.level`. The switch toggles:

* **On, script attached and loaded:** writes `light.led`, `light.level` (the
  LED's remembered target in the LED panel, legacy default 0.1 / 0.5 for the
  laser, as the legacy code used the LED's own target) and
  `light.enabled = true`.
* **On, script not attached:** edits the run configuration: attaches `cycle`
  (required: `light` follows `cycle.light_until`) and `light`, with those
  values as initial values. Only possible before the first start in the
  experiment; afterwards the reactor answers `409 invalid_state` ("the scripts
  are fixed after the first start") and the toast says so.
* **Off, script loaded:** `light.enabled = false` (the LED goes off within 2 s).
  Off before the first start detaches the script.

`light` owns `led_a`…`led_g` and `laser`: manual writes to them answer
`resource_busy` once it is attached. It cannot be combined with custom program
C1 (both own `led_d`); the reactor's `Script` error is shown.

### Custom programs (`/SetCustom/<Program>/<Status>`, `std/custom/c1..c6.rhai`)

Program `C1`…`C6` maps to the script `c1`…`c6`; `Status` becomes the legacy
`Custom.Status`: the option `setpoint` (C1–C3) or `start` (C4–C6, the initial
time point). Switching **on** attaches `cycle` + the script with that option
as an initial value; the legacy switch toggles, so pressing it while any
program is on detaches it. Both only work **before the first start** in the
experiment (afterwards `409 invalid_state`; there is no way to stop a loaded
script, change the parameters with `PUT /api/v1/reactors/{id}/variables/c1.kp`
etc.). Only one program at a time (they share `uv`; C1 owns `led_d`/`led_f`).
Shown: `Custom.ON` = a program script is attached; `Program`; `Status` =
`setpoint` (C1–C3) or `timept` (C4–C6); `param1..3` = the program's exports
(`green/red/integral`, `uv_level/integral[/integral2]`, `uv_level[/dose_s]`).
The legacy `InputParameters_M?.csv` is replaced by the programs' options
(`kp`, `ki`, `balance`, …), which the API can change at any time.

### `/getSysdata/` history columns

`time.record` is `t_exp` in seconds (the JS divides by 3600). Columns come
from the keys of `sample` records (`history(names)`, only the mapped names are
requested; the `manual.*` keys of manual-measurement samples and the sensors'
`temp.*` are not used). Several scripts add samples at their own pace and a
point only holds that source's keys, so a column **carries its last value
forward** (0 before the first):

| `sysData` | key |
|---|---|
| `OD.record`, `OD.targetrecord` | `cycle.od`, `cycle.od_target` |
| `Thermostat.record` | `thermostat.target` |
| `Thermometer{IR,Internal,External}.record` | `cycle.temp_ir/_internal/_external` (the cycle's record rows; `temp.*` is not `record`-flagged) |
| `Pump1..4.record` | `pumpN.rate` |
| `GrowthRate.record` | `cycle.growth_rate` |
| `FPn.BaseRecord/Emit1Record/Emit2Record` | `cycle.fpN_base/_emit1/_emit2` |

Tentative timestamps already carry known clock corrections. Manual
measurements during a run also show up as `manual.*` samples (CSV, `/records`),
and as the "newer than the variable" values in the UI until the cycle writes
again.

## `/api/v1` additions in 5.1b

* `GET /reactors/{id}/records`: without `after_seq` it returns the **latest**
  `limit` records (a probe call for `last_seq`, then a page from `last_seq -
  limit`), which the reactor serves from its in-memory tail. An explicit
  `after_seq` older than that tail makes the reactor read the packet files
  (up to the whole experiment): use `/history` for charts and page forward from
  `last_seq` for new records.
* **CSV export only through the supervisor.** `GET
  /experiments/{folder}/export.csv?device=` and `GET
  /experiments/{folder}/export/{file}` both call the supervisor's `export_csv`
  and stream a path **it returned**; the web service never builds export paths,
  lists the experiment folders or writes CSV itself (a file that merely sits in
  the folder is a 404). `?include_unresolved=1` as for `export_csv`.

## Approximated or missing legacy features

* **Terminal** shows the adapter's own lines (errors, start/stop) and the
  reactor's current alerts, not a log of every action.
* **`OD.Measuring` is always 0**: the LED buttons are never greyed out while
  the cycle script measures (it darkens the other LEDs itself).
* **ON of a raw output is derived** from the variable, so "on at target 0"
  does not exist, and a remembered target is lost when `chibio-web` restarts
  (or on `ExperimentReset`).
* **Pump1 / Pump2 cannot be run by hand during a run** (`cycle` owns them in
  every mode, `off` writes 0); use the chemostat (`cycle.mode`,
  `cycle.chemostat_p1`, only through the API) or stop the run. **Stir** and the
  pump directions change at the end of the next cycle (they are options).
* **Thermostat ON** is the script's `enabled` export, not a separate thread:
  it only has an effect while the run is active.
* **Heat** is not exposed (the legacy UI had no heater button either).
* **Reset** does not wipe data; use *New experiment* / *End experiment*.
* **Scan** always rescans all slots. **MeasureTemp** refreshes all three
  thermometers.
* **Light / custom programs** can only be (de)selected before the first start
  of a run in an experiment (see above); the legacy "turn on in the middle of an
  experiment" is not possible because the scripts are snapshotted at the first
  start. A light script that is loaded can still be switched with
  `light.enabled`.
* **Not available:** characterisation (`CharacteriseDevice`; a stub in legacy),
  the Chemostat switch and `Integral`/`last` thermostat internals in the JSON
  (constants), the `biofilm` table, the `AS7341.channels`/`current` raw ADC
  fields (zeros), and the CSV filenames of the legacy software (use
  `GET /api/v1/experiments/current/export.csv?device=<id>`).
* **Pending values** (before the first start) are validated by the start, not
  when typed.
* **Several browsers** share one selected device (as in the legacy UI).
* The page still loads jQuery, Bootstrap and Google Charts from CDNs (needs
  internet in the browser, as before).
