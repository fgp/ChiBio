# Chi.Bio OS — UI redesign (proposal, draft)

Status: **draft for discussion**. The backend changes this needs are in
[UI-BACKEND.md](UI-BACKEND.md). Follows REFACTORING.md §5.6 ("a proper UI
redesign is a separate follow-up project"). The legacy page and its adapter
(docs/UI-ADAPTER.md) keep working until the new UI replaces them.

## 1. Why the legacy page does not fit any more

The legacy page is built around the Flask model: one global `sysData` dict,
eight fixed slots, one "selected device", a switch per thread. The new stack
has a different model, and the adapter shows the strain in its "approximated
or missing" list:

| New model | Legacy page |
|---|---|
| Reactors are **devices** (`DeviceId`), with readable names per experiment; the slot is incidental | M0–M7 buttons, one selected slot shared by all browsers |
| A run is a **set of scripts** fixed at the first start; before that, a run configuration with initial values | switches that start/stop threads at any time; "pending values" faked by the adapter |
| **Variables** with metadata: kind (raw / option / export / sensor / calibration), owner, type, unit, range, description | hard-coded fields; ownership only surfaces as error toasts |
| Script health (`Loaded`/`Idle`/`InHandler`/`Failed`), timers, last error with line/column | none |
| Lifecycle `WaitingForReactor` / `Idle` / `Running` / `Paused` / `Stopping`, HAL and process state, heater lock, clock trust | one `Experiment.ON` flag; banners bolted on by `chibio-ui.js` |
| Record stream with events (`start`, `resume`, `script_failed`, `ownership_changed`, …) | a terminal of free text |
| Experiments are device-wide, explicit create/end, CSV export | per-device CSV written continuously |
| Custom scripts (`Inline`), not only the std library | six fixed custom programs |

It also loads jQuery, Bootstrap, Google Charts and `chi.bio` resources from the
internet, which the device's network often does not have.

## 2. Goals and non-goals

Goals
* Show **all reactors at once** (overview), with drill-down into one.
* Make the new concepts visible and usable: experiment lifecycle, run
  configuration before the first start, scripts and their health, variable
  ownership ("controlled by cycle"), clock trust, faults.
* Work **offline**: every asset is served by `chibio-web`; nothing from CDNs.
* Live without hammering the reactors: one server-push stream per browser
  instead of 4 RPCs per poll per tab.
* Generic where it can be: any script's options/exports appear with sensible
  controls from their metadata, so a custom script needs no UI code. Curated
  where it matters: the std scripts (`cycle`, `thermostat`, `light`) get a
  hand-made layout.
* Usable on a laptop and a tablet at the bench.

Non-goals (for now)
* Authentication / multi-user permissions (the device is on a lab LAN, as
  before). Revisit if the device is ever reachable from outside.
* A script editor with debugging. Uploading/pasting an inline script and
  viewing the source is in scope; editing in-browser with syntax checking is a
  later step.
* Data analysis beyond live charts and CSV export.

## 3. Features

Priorities: **M** = first usable version (replaces the legacy page for the
standard workflow), **L** = later, **N** = deliberately not. "Legacy" says
whether the old page had it. ⚠ marks a point that needs a decision.

### 3.1 System and clock
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| S1 | Status bar: HAL up/healthy, bus, watchdog, supervisor/HAL versions | M | no |
| S2 | Clock trust shown; **Confirm time** (browser time pre-filled) | M | adapter |
| S3 | Rescan devices | M | yes |
| S4 | Per-reactor process state; restart a reactor process | M | no |
| S5 | Reset device fault; reset heater lock, with the lock's reason | M | no |
| S6 | Safety profile shown (test / production cap) | M | no |

### 3.2 Experiments
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| X1 | Create experiment (name; confirms the time if needed) | M | adapter |
| X2 | End experiment (confirm; lists reactors that will stop) | M | adapter |
| X3 | List past experiments; CSV export per reactor | M | partly (CSV files) |
| X4 | Readable reactor names per experiment | M | no |
| X5 | Export of all reactors in one download (zip) | L | no |
| X6 | Experiment notes / description ⚠ (needs storage in the experiment DB) | L | no |

### 3.3 Overview (all reactors at once)
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| O1 | One card per reactor: name, slot, run state, OD, IR temperature, growth rate, setpoints, script health, alerts | M | no (one device at a time) |
| O2 | Sparklines of OD and temperature on the card | M | no |
| O3 | Empty / absent / faulted slots shown as such | M | partly |
| O4 | Bulk actions on selected reactors (start, stop, set a value) ⚠ | L | no |

### 3.4 Run setup (before the first start in an experiment)
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| R1 | Standard preset (thermostat + cycle); add light; add one custom program C1–C6 | M | switches |
| R2 | Initial values for every option / writable export of the chosen scripts, with defaults, ranges, units | M | adapter ("pending values") |
| R3 | Validate before start (dry run), errors with script line | M | no |
| R4 | Copy a setup to other reactors | M ⚠ | no |
| R5 | After the first start: setup shown read-only (scripts, origin, hash, initial values) | M | no |
| R6 | Custom inline script (upload / paste) | L ⚠ | no |
| R7 | Saved setups ("templates") reusable across experiments | L | no |

### 3.5 Run control (std scripts, curated)
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| C1 | Start / stop; start blocked with the reason (no experiment, clock, device not ready) | M | yes |
| C2 | Cycle: mode (turbidostat / chemostat / off), OD target, chemostat rate, volume, zigzag + width, stir on/level, pump 1/2 direction | M | mostly (chemostat rate: no) |
| C3 | Thermostat: target, enabled | M | yes |
| C4 | Light: LED, level, enabled | M | yes |
| C5 | FP1–FP3 measurement settings (LED, bands, gain, enabled) | M | yes |
| C6 | Custom program parameters (kp, ki, setpoint, …) changeable during a run | M | no (CSV file) |
| C7 | "Takes effect at the end of the next cycle" hints for options | M | no |
| C8 | Generic panel for any script's options / writable exports (from metadata) | M | no |

### 3.6 Manual control
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| H1 | LEDs A–I, white (with scale), laser, UV, stir, pumps 1–4 (rate, direction, period) | M | yes (period: no) |
| H2 | Owner shown on each output; disabled with "controlled by cycle" when script-owned; release to safe | M | no |
| H3 | All outputs off (release all manual) | M | "Reset" |
| H4 | Manual heater ⚠ | N (proposed) | no |

### 3.7 Measurements and calibration
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| G1 | Spectrum (gain) as bar chart + table | M | table |
| G2 | Temperatures now (all three) | M | yes |
| G3 | Measure OD now | M | yes |
| G4 | OD calibration: see §3.7a | M | yes |
| G5 | Ad-hoc FP measurement (LED, bands, gain) | M | yes |
| G6 | Device characterisation | N | stub |

#### 3.7a OD calibration

How it works today (unchanged from legacy): the laser reading `raw` becomes
`od = b·r + a·r²` with `r = log10(od.zero / raw)`. Calibration
(`calibrate_od {actual_od, raw?}`) solves for the `od.zero` that makes the
current (or a given) raw reading read as `actual_od`; `a`, `b` are
`od.cal_a` / `od.cal_b` (legacy 0.226 / 1.833) and stay fixed. Each
calibration writes an `od_calibrated` event `{raw, actual_od, od_zero}`.

**Intended workflow (user, 2026-12-09).** Calibration is a procedure of
its own script, `std/od_calibration.rhai`, which runs before the cycle
starts; the UI only starts it and shows its progress. It relies on **active
and inactive scripts** (UI-BACKEND.md B1): only active scripts run handlers and own
resources, so the calibration script and the cycle can own the stirrer one
after the other.

Per reactor:

1. **Preparation.** The run is started (experiment, clock, scripts fixed as
   today) with **no script active**. The user enables the controllers one by
   one; typically the thermostat first, so the medium warms up.
2. **Calibration.** **Start calibration** asks for the true OD (default 0 =
   blank medium), writes the option `od_calibration.true_od` and activates
   `od_calibration`, which takes `stir` and runs until **the script decides**
   the readings have settled, or the user cancels it (deactivates it). There
   is no "accept now": the user tunes the settling criteria through the
   script's options (K4a) before starting the calibration (decided, user
   2026-12-09):
   1. **Wait for the temperature to converge**, stirring at `stir_level`:
      |`temp.ir` − `thermostat.target`| < *temp_tol* (e.g. 0.3 °C) for
      *temp_hold* (e.g. 5 min) with no trend. Skipped (and said so) if the
      thermostat is disabled.
   2. **Measure until settled.** Every *interval* (~15 s): stir off, 5 s
      settle, a raw OD reading (the cycle's protocol), stir back on. The raw
      readings feed an exponentially weighted mean and variance of
      `log10(raw)`.
   3. **Settled** when there are at least *n_min* readings, the standard
      error of the EW mean is below a tolerance (relative, on `raw`), and
      there is no trend (|EW slope| × window below the tolerance). The
      script stores the new zero in its `state`, publishes it as the
      export `od_calibration.zero`, records the
      calibration result (UI-BACKEND.md B2), and **deactivates itself** (the stirrer is
      released).
   4. **No timeout** (decided, user 2026-12-09): it runs until it has
      settled or the user cancels it. A result at the `od.zero` clamp is not
      accepted; the script keeps measuring and says so.

   Progress is live from exports: `od_calibration.status`
   (`waiting_temperature` / `measuring` / `settled`), readings, mean, standard error, slope, temperature
   deviation, `message`. `od_calibration.calibrated` (bool, persisted) says
   whether a zero was set in this experiment; a cancelled recalibration
   leaves it and the previous zero unchanged.
3. **Regulation.** After inoculation, **Start cycle** activates `cycle`
   (it takes `stir`, `pump1`, `pump2`). The cycle reads
   `od_calibration.zero` and converts its raw readings to OD with it.
   * Activating `cycle` before the OD is calibrated **fails with an error
     raised by the cycle script** itself (its activation check, UI-BACKEND.md
     B1), e.g. *"OD not calibrated in this experiment: run the calibration
     first"*. The UI shows the script's message.
   * Activating `cycle` while `od_calibration` is still active fails with
     "stir is owned by od_calibration"; the UI offers to cancel the
     calibration first.

The cycle reads `od_calibration.zero` (decided, user 2026-12-09); the
script, the raw measurement and the cycle changes are UI-BACKEND.md B2.

| ID | Feature | Prio | Legacy |
|---|---|---|---|
| K1 | **Start calibration** per reactor (true OD, default 0); live progress; result or failure reason | M | manual one-shot |
| K2 | Calibration shown: `od_calibration.zero`, when and against what OD it was calibrated (from the recorded calibration result, UI-BACKEND.md B2) | M | no |
| K3 | Cancel a running calibration (deactivates `od_calibration`) | M | — |
| K4 | Start calibration on several reactors at once (same blank medium) | M ⚠ | no |
| K4a | Settling parameters (EW factor, tolerance, n_min, interval, temperature tolerance and hold time) as `od_calibration` options with sensible defaults | M | — |
| K4b | **Start cycle** per reactor (and for several): activates `cycle`; refused with the cycle script's own error if the OD is not calibrated | M | — |
| K5 | Calibration history per reactor (all recorded calibration results of the experiment) | L | no |
| K6 | Edit `od.cal_a` / `od.cal_b` (advanced; e.g. per-device fit) | L | no |
| K7 | Fit `a`, `b` from several known-OD standards (multi-point calibration) | L ⚠ | no |
| K8 | Recalibration after the cycle has started | N (proposed) | yes |

The calibration holds for the experiment only (decided, user 2026-12-09): it
survives restarts within the experiment, and a new experiment is
calibrated again.

### 3.8 Data and charts
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| D1 | Live charts per reactor: OD + target, growth rate, temperatures + setpoint, pump rates, FP channels | M | yes |
| D2 | Time range (1 h / 6 h / 24 h / all, zoom) | M ⚠ (needs long-range history) | no |
| D3 | Any recorded variable can be charted | L | no |
| D4 | Compare reactors on one chart (e.g. OD of all) | L ⚠ | no |
| D5 | Tentative / corrected timestamps and gaps marked | M | no |
| D6 | Manual measurements shown as points on the charts | L | no |

### 3.9 Events and diagnostics
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| E1 | Alert banners (paused, faulted, script failed, heater lock, clock) | M | adapter |
| E2 | Event log per reactor (start/stop/resume, script errors, ownership, device unavailable, heater lock, variable writes, calibrations), filterable | M | terminal |
| E3 | Script status: state, timers, last run, failures, last error with line/column | M | no |
| E4 | Script source view; committed `state` map | L | no |
| E5 | Notifications when the page is in the background (browser notifications) | L | no |

### 3.10 Cross-cutting
| ID | Feature | Prio |
|---|---|---|
| Z1 | Works offline (no CDN) | M |
| Z2 | Several browsers at once, each with its own view (no shared "selected device") | M |
| Z3 | Laptop and tablet layouts | M |
| Z4 | Light and dark theme | L |
| Z5 | Authentication | N (lab LAN) ⚠ |
| Z6 | English only | M |

Legacy features dropped on purpose: characterisation (a stub), the chi.bio
news frame and logo from the internet, the `biofilm` table, legacy CSV file
names.

## 4. Information architecture

```
┌ Top bar: experiment name + age · clock state · system health · [New/End experiment]
│
├ Overview            one card per reactor: name, slot, run state, OD / temp /
│                     growth rate with sparklines, script health dots, alerts
├ Reactor <name>      tabs:
│   ├ Dashboard       charts (OD, temperature, pumps, FP), key setpoints,
│   │                 start/stop, measurements on demand
│   ├ Run setup       scripts to attach (library picker, inline upload),
│   │                 initial values; locked (read-only) after the first start
│   ├ Controls        options and writable exports grouped by script;
│   │                 manual outputs (LEDs, pumps, stir, UV) with owner shown
│   ├ Scripts         state, timers, last run, errors with line, source view
│   ├ Calibration     OD zero, spectrum measurement, temperatures
│   └ Events          the record stream's events, filterable by kind/source
├ Experiments         list (current + past), export CSV per device, rename reactors
└ System              HAL health, processes, clock confirm, rescan,
                      reset fault / heater lock, versions
```

Key flows
1. **Start an experiment**: New experiment (name; confirm time if needed) →
   for each reactor: Run setup (std preset or custom) → Start. Start is
   blocked with a clear reason (no experiment, clock unconfirmed, device not
   ready) instead of a failing request.
2. **Watch**: Overview; banners for paused / failed / faulted reactors.
3. **Intervene**: change a setpoint or option (takes effect at the script's
   next read; the UI says when options are applied "at the end of the next
   cycle"); manual outputs are disabled and labelled "controlled by
   script:cycle" when owned.
4. **End and export**: End experiment (confirm) → Experiments → download CSV.

## 5. API (`/api/v2`)

`/api/v1` stays as is (chibioctl, tests). v2 is shaped by the UI's needs.

### 5.1 Live stream
`GET /api/v2/stream` — Server-Sent Events. `chibio-web` polls the supervisor
and the reactors **once** for all connected browsers (shared poller, ~1 s for
status, variables only when `VarSnapshot.version` changed) and fans out:

| Event | Payload |
|---|---|
| `system` | `SystemHealth` (on change) |
| `reactor` | `{device_id, status}` (on change) |
| `vars` | `{device_id, version, changed: [VarEntry]}` (deltas; full snapshot on connect) |
| `records` | `{device_id, records: [Record]}` (new events and samples, via `records(after_seq)`) |
| `gone` | `{device_id}` |

The browser keeps a local model; reconnects get a fresh full state. SSE over
plain HTTP needs no extra dependency in axum and works through proxies.

### 5.2 Requests
Mostly v1 regrouped, plus:

* `GET /api/v2/reactors/{id}` — status + variables + scripts in one response
  (initial load of a reactor page).
* `POST /api/v2/reactors/{id}/scripts/{name}/activate`, `/deactivate`
  (UI-BACKEND.md B1).
* `GET /api/v2/reactors/{id}/history?names=&from_t_exp=&to_t_exp=&max_points=`
  — chart data at any range (B4).
* `GET /api/v2/reactors/{id}/events?before_seq=&kinds=` — paged events (B6).
* `GET /api/v2/library` — the script library with declarations (B5).
* `POST /api/v2/reactors/{id}/config:validate` — dry run of `configure` (B5).
* `PUT /api/v2/reactors/{id}/variables` — several variables in one request
  (all-or-nothing is not possible across a store; report per variable).

### 5.3 Metadata
Controls are generated from the variable metadata, extended with labels,
validated choices, groups, steps and an `advanced` flag (UI-BACKEND.md B3).

## 6. Frontend

* Served by `chibio-web` from `web/` (built assets embedded in the binary or
  installed next to it), so the device needs no internet.
* Stack: see open question Q1.
* Charts: **uPlot** (~45 KB, fast with many points, good for time series).
* One client-side store fed by the SSE stream; components render from it.
* Errors from `ControlError` map to messages (`resource_busy` → "controlled
  by …", `out_of_range` with the range, `clock_unconfirmed` → opens the
  confirm dialog).
* Units and times: experiment time as `d h:mm`, wall time local; tentative
  timestamps marked.

## 7. Work packages (sketch)

| WP | Content |
|---|---|
| U1 | API v2 skeleton: SSE stream with shared poller, aggregate reactor endpoint, tests against the fake backend |
| U2 | Frontend skeleton + build/embedding, Overview, top bar, System page |
| U3 | Reactor dashboard (charts from in-memory history), controls generated from metadata |
| U4 | Experiment flows: create/end, Run setup, CSV export, reactor names |
| U5 | Curated std-script layouts (needs B3) |
| U6 | Charts with time ranges, Events page (needs B4, B6) |
| U7 | Run setup with library and validation, inline scripts, script source view (needs B5) |
| U8 | Device test, retire the legacy adapter (or keep it under `/legacy`) |

## 8. Open questions

* ~~Q1 Frontend stack~~ — decided: no build step (Preact + htm + signals,
  uPlot, vendored).
* **Q2 Legacy UI.** Keep it reachable under `/legacy` until the new UI covers
  everything, or remove it (and the adapter) once U4 is done?
* Backend questions (metadata contract change, where long-range history is
  read, script events in the record stream, run stop/start and the active
  set, the LEDF OD path): see UI-BACKEND.md.
