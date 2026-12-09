# Chi.Bio OS — UI redesign (proposal, draft)

Status: **plan, draft** (updated 2026-12-09 with the decisions on
controllers and OD calibration). The backend changes this needs are in
[UI-BACKEND.md](UI-BACKEND.md). Follows REFACTORING.md §5.6 ("a proper UI
redesign is a separate follow-up project"). **The legacy page, its adapter
and `/api/v1` are removed on this branch** (decided, user 2026-12-09): once
it is merged, the legacy UI is gone.

## 1. Why the legacy page does not fit any more

The legacy page is built around the Flask model: one global `sysData` dict,
eight fixed slots, one "selected device", a switch per thread. The new stack
has a different model, and the adapter shows the strain in its "approximated
or missing" list:

| New model | Legacy page |
|---|---|
| Reactors are **devices** (`DeviceId`), with readable names per experiment; the slot is incidental | M0–M7 buttons, one selected slot shared by all browsers |
| A reactor is **added to an experiment** once, with its set of scripts (controllers) fixed from then on; each controller is switched on and off on its own (UI-BACKEND.md B1; no run start/stop) | switches that start/stop threads at any time; "pending values" faked by the adapter |
| **Variables** with metadata: kind (raw / option / export / sensor / calibration), owner, type, unit, range, description | hard-coded fields; ownership only surfaces as error toasts |
| Script health (`Loaded`/`Idle`/`InHandler`/`Failed`), timers, last error with line/column | none |
| Reactor state (joined or not, `Paused`, `WaitingForReactor`), HAL and process state, heater lock, clock trust | one `Experiment.ON` flag; banners bolted on by `chibio-ui.js` |
| Record stream with events (`start`, `resume`, `script_failed`, `ownership_changed`, …) | a terminal of free text |
| Experiments are device-wide, explicit create/end, CSV export | per-device CSV written continuously |
| Custom scripts (`Inline`), not only the std library | six fixed custom programs |

It also loads jQuery, Bootstrap, Google Charts and `chi.bio` resources from the
internet, which the device's network often does not have.

## 2. Goals and non-goals

Goals
* Show **all reactors at once** (overview), with drill-down into one.
* Make the new concepts visible and usable: experiment lifecycle, adding a
  reactor with its controllers, controllers and their health, variable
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
| X2 | End experiment (confirm; lists the reactors with controllers on, which are switched off) | M | adapter |
| X3 | List past experiments; CSV export per reactor | M | partly (CSV files) |
| X4 | Readable reactor names per experiment | M | no |
| X5 | Export of all reactors in one download (zip) | L | no |
| X6 | Experiment notes: free text, editable while the experiment is current and afterwards, exported with the data (UI-BACKEND.md B7) | M | no |

### 3.3 Overview (all reactors at once)
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| O1 | One card per reactor: name, slot, phase (§4.1), OD, IR temperature, growth rate, setpoints, script health, alerts | M | no (one device at a time) |
| O2 | Sparklines of OD and temperature on the card | M | no |
| O3 | Empty / absent / faulted slots shown as such | M | partly |
| O4 | Bulk actions: select several reactor cards and apply one action to all (add to the experiment, switch a controller, Calibrate, all off, set one value) | L (decided; a small change later) | no |

### 3.4 Adding a reactor to the experiment (setup)
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| R1 | **Add to experiment** with the standard preset (thermostat + od_calibration + cycle); optionally light and one custom program C1–C6. All controllers start switched off | M | switches |
| R2 | Settings of every controller (options / writable exports, with defaults, ranges, units) editable while it is off, before switching it on — no separate "initial values" (UI-BACKEND.md B1.1) | M | adapter ("pending values") |
| R3 | Validate the setup before adding (dry run), errors with script line | M | no |
| R4 | Copy a setup to other reactors | L (not needed now; calibration is per reactor anyway) | no |
| R5 | After adding: setup shown read-only (scripts, origin, hash) | M | no |
| R6 | Custom inline script (upload / paste) | L | no |
| R7 | Saved setups ("templates") reusable across experiments | L | no |

### 3.5 Controllers (std scripts, curated)
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| C0 | **Controllers**: every attached script with an on/off switch (activate / deactivate, B1), its state, and the refusal message when it cannot be switched on ("OD not calibrated …", "stir is owned by od_calibration") | M | switches |
| C1 | **All off** per reactor: every controller off, outputs safe; the reactor stays in the experiment. Adding a reactor is blocked with the reason (no experiment, clock unconfirmed, device not ready) | M | yes (Stop) |
| C2 | Cycle: mode (turbidostat / chemostat / off), OD target, chemostat rate, volume, zigzag + width, stir on/level, pump 1/2 direction | M | mostly (chemostat rate: no) |
| C3 | Thermostat: target, enabled | M | yes |
| C4 | Light: LED, level, enabled; switched on and off as a controller (B1) | M | yes |
| C5 | FP1–FP3 measurement settings (LED, bands, gain, enabled) | M | yes |
| C6 | Custom programs: switched on and off as controllers (B1); parameters (kp, ki, setpoint, …) changeable at any time | M | no (CSV file) |
| C7 | "Takes effect at the end of the next cycle" hints for options | M | no |
| C8 | Generic panel for any script's options / writable exports (from metadata) | M | no |

### 3.6 Manual control
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| H1 | LEDs A–I, white (with scale), laser, UV, stir, pumps 1–4 (rate, direction, period) | M | yes (period: no) |
| H1a | **Pumps and stirring by hand for filling the reactor at the start and cleaning at the end** (prominent on the reactor page; usable whenever no controller owns them, e.g. before the cycle is switched on and after it is switched off) | M | yes |
| H2 | Owner shown on each output; disabled with "controlled by cycle" when script-owned; release to safe | M | no |
| H3 | All outputs off (release all manual) | M | "Reset" |
| H4 | Manual heater | N (decided) | no |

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

The conversion is unchanged from legacy: the laser reading `raw` becomes
`od = b·r + a·r²` with `r = log10(zero / raw)`; `a`, `b` stay fixed (legacy
0.226 / 1.833). Since B2 the `zero` comes from the calibration script
(`od_calibration.zero`, kept for the experiment); there is no one-shot
`calibrate_od` any more, and OD reads as missing until the experiment has
a calibration.

**Intended workflow (user, 2026-12-09).** Calibration is a procedure of
its own script, `std/od_calibration.rhai`, which runs before the cycle
starts; the UI only starts it and shows its progress. It relies on **active
and inactive scripts** (UI-BACKEND.md B1): only active scripts run handlers and own
resources, so the calibration script and the cycle can own the stirrer one
after the other.

Per reactor:

1. **Preparation.** The reactor is added to the experiment (its scripts are
   fixed from then on) with **no controller on**. The user enables the controllers one by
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
      settled or the user cancels it. A zero outside the plausible range (legacy limits 0 … 100 000) is not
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
| K4 | Start calibration on several reactors at once (part of bulk actions, O4) | L | no |
| K4a | Settling parameters (EW factor, tolerance, n_min, interval, temperature tolerance and hold time) as `od_calibration` options with sensible defaults | M | — |
| K4b | **Start cycle** per reactor: activates `cycle`; refused with the cycle script's own error if the OD is not calibrated | M | — |
| K5 | Calibration history per reactor (all recorded calibration results of the experiment) | L | no |
| K6 | Edit `od.cal_a` / `od.cal_b` (advanced; e.g. per-device fit) | L | no |
| K7 | Multi-point calibration: calibrate with several samples of known OD (e.g. 0, 0.5, 1.0) and fit the curve constants `a`, `b` per device, instead of the fixed legacy constants and only adjusting the zero | N (decided: hard in practice; calibration is on empty medium before inoculation) | no |
| K8 | Recalibration after the cycle has started | N (proposed) | yes |

The calibration holds for the experiment only (decided, user 2026-12-09): it
survives restarts within the experiment, and a new experiment is
calibrated again.

### 3.8 Data and charts
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| D1 | Live charts per reactor: OD + target, growth rate, temperatures + setpoint, pump rates, FP channels | M | yes |
| D2 | Time range (1 h / 6 h / 24 h / all, zoom) | M (phase 3, needs long-range history) | no |
| D3 | Any recorded variable can be charted | L | no |
| D4 | Compare reactors on one chart (e.g. OD of all) | L (nice to have) | no |
| D5 | Tentative / corrected timestamps and gaps marked | M | no |
| D6 | Manual measurements shown as points on the charts | L | no |

### 3.9 Events and diagnostics
| ID | Feature | Prio | Legacy |
|---|---|---|---|
| E1 | Alert banners (paused, faulted, script failed, heater lock, clock) | M | adapter |
| E2 | Event log per reactor (joined, controllers on/off, resume, script errors, ownership, device unavailable, heater lock, variable writes, calibrations), filterable. **Removed from the UI for now (user, 2026-12-09)**: the UI may not read records; waits for a backend log API that serves the log for display (docs/todos.md) | M | terminal |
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
| Z5 | Authentication | N (decided) |
| Z6 | English only | M |

Legacy features dropped on purpose: characterisation (a stub), the chi.bio
news frame and logo from the internet, the `biofilm` table, legacy CSV file
names.

## 4. Information architecture

### 4.1 Reactor phases

**Superseded (user, 2026-12-10): the UI holds no business logic.** It shows
the backend's states as they are (device state, run state, each script's
state, `od_calibration.status`) and computes no phase. A summary label, if
wanted, would be a backend export (docs/todos.md). The table below is kept
only as the description of the workflow's stages:

| Phase | Condition |
|---|---|
| **No experiment** | no current experiment (manual control only) |
| **Not added** | experiment, reactor not joined (setup editable; manual control) |
| **Added** | joined, no controller on, not calibrated |
| **Calibrating** | `od_calibration` active (with its `status`: waiting for temperature / measuring) |
| **Calibrated** | `od_calibration.calibrated`, `cycle` off |
| **Regulating** | `cycle` on |
| **Paused / Waiting / Faulted** | `Paused`, `WaitingForReactor`, device faulted or absent (banner with the reason) |

The phase appears on the overview card and in the reactor header, together
with the next action (Add to experiment → Calibrate → Start cycle). Which
other controllers are on (thermostat, light, a custom program) shows next to
it.

### 4.2 Pages

```
┌ Top bar: experiment name + age · clock state · system health · [New/End experiment]
│
├ Overview            one card per reactor: name, slot, phase + next action,
│                     OD / IR temperature / growth rate with sparklines,
│                     controller dots (on / off / failed), alerts
├ Reactor <name>      header: phase, next action, controller switches, All off
│   ├ Dashboard       charts (OD + target, growth rate, temperatures +
│   │                 setpoint, pumps, FP), key values, calibration status
│   ├ Controllers     one panel per attached script: switch, state, options
│   │                 and writable exports (curated for the std scripts,
│   │                 generated otherwise), diagnostics (timers, last run,
│   │                 last error with line/column)
│   ├ Calibration     Calibrate (true OD), live progress (temperature
│   │                 deviation, readings, mean, standard error, slope),
│   │                 cancel; current zero and when/against what it was set
│   ├ Manual          outputs (LEDs, laser, UV, stir, pumps) with owner,
│   │                 release, all off; measurements (spectrum, temperatures,
│   │                 OD, FP)
│   └ Setup           scripts to attach (preset, light, custom program),
│                     validate, Add to experiment; read-only afterwards
│                     (scripts, origin, hash)
├ Experiments         current + past, CSV export per reactor, reactor names
└ System              HAL health, processes, clock confirm, rescan,
                      reset fault / heater lock, safety profile, versions
```

Each browser keeps its own selection (URL routes such as
`#/reactor/<device_id>/calibration`), so several browsers do not interfere.

### 4.3 Key flows

1. **Prepare.** New experiment (name; confirm the time if needed). For each
   reactor: Setup → preset, optional light or custom program, validate →
   **Add to experiment**. Nothing is switched on yet; pumps and stirrer can
   be run by hand to fill the reactor.
2. **Warm up.** Set the thermostat target and switch the thermostat on.
3. **Calibrate.** **Calibrate** (true OD, default 0). The calibration waits
   for the temperature, measures until it has settled and switches itself
   off; the phase becomes *Calibrated*. Cancel is always possible; the
   settling criteria are options set before starting.
4. **Inoculate, then Start cycle.** Set the cycle's options (mode, OD
   target, …) and switch it on. Switching it on before calibration is
   refused with the cycle's own message, shown as is.
5. **Run.** Watch the overview; banners for paused / failed / faulted
   reactors. Change setpoints and options (the UI says when an option takes
   effect: "at the end of the next cycle"). Switch light or a custom program
   on and off as needed. Manual outputs owned by a controller show "controlled
   by cycle" and are disabled.
6. **All off** switches every controller of a reactor off (outputs safe); the
   reactor stays in the experiment and controllers can be switched on again
   one by one. Pumps and stirrer by hand for cleaning.
7. **End and export.** End experiment (confirm; lists the reactors with
   controllers still on) → Experiments → download CSV.

## 5. API (`/api/v2`)

`/api/v1` is gone (U0); v2 starts from its endpoints and is shaped by the
UI's needs. With B1, `configure` / `start` / `stop` gave way to
`POST /reactors/{id}/join` (empty body: the standard set),
`/scripts/{name}/activate`, `/scripts/{name}/deactivate` and `/all_off`
(the last two on the urgent lane).

### 5.1 Live stream
`GET /api/v2/stream` — Server-Sent Events. `chibio-web` polls the supervisor
and the reactors **once** for all connected browsers (shared poller, ~1 s for
status, variables only when `VarSnapshot.version` changed) and fans out:

| Event | Payload |
|---|---|
| `system` | `SystemHealth` (on change) |
| `reactor` | `{device_id, status}` (on change) |
| `vars` | `{device_id, version, changed: [VarEntry]}` (deltas; full snapshot on connect) |
| `updates` | `{device, updates: [{seq, t_exp, t_tentative, name, value}], last_seq, reset}` (new recorded values, via `variable_updates(after_seq)`, UI-BACKEND.md B9; they continue a history's `last_seq`; `reset`: reload the history). The UI reads no records. |
| `gone` | `{device_id}` |

The browser keeps a local model; reconnects get a fresh full state. SSE over
plain HTTP needs no extra dependency in axum and works through proxies.

### 5.2 Requests
Mostly v1 regrouped, plus:

* `GET /api/v2/reactors/{id}` — status + variables + scripts in one response
  (initial load of a reactor page).
* `POST /api/v2/reactors/{id}/join` (`RunConfig`: add to the experiment),
  `POST /api/v2/reactors/{id}/scripts/{name}/activate`, `/deactivate`,
  `POST /api/v2/reactors/{id}/all_off` (UI-BACKEND.md B1).
* `GET /api/v2/experiments/{folder|current}/history?device=&names=&from=&to=&points=`
  — chart data at any range, everything up to now (committed or not), through
  the supervisor's `experiment_history` (B9). The charts load it once per
  window and append the stream's `updates` after its `last_seq`.
* Events per reactor: removed (a backend log API is a todo, §3.9).
* `GET /api/v2/library` — the script library with declarations (B5).
* `POST /api/v2/reactors/{id}/config:validate` — dry run of `join` (B5).
* `PUT /api/v2/reactors/{id}/variables` — several variables in one request
  (all-or-nothing is not possible across a store; report per variable).

### 5.3 Metadata
Controls are generated from the variable metadata, extended with labels,
validated choices, groups, steps and an `advanced` flag (UI-BACKEND.md B3).

## 6. Frontend

Decided: **no build step** (user, 2026-12-09).

* **Stack** (vendored at fixed versions under `web/vendor/`, about 35 KB
  gzipped): Preact + hooks, htm (JSX-like templates in plain JS),
  @preact/signals (the store), uPlot (charts). Our own CSS with custom
  properties; no Bootstrap. An import map in `index.html` maps the bare
  imports to the vendored files.
* **Layout:** `web/index.html`, `web/app/{main,store,api,stream,router}.js`,
  `web/app/pages/*.js`, `web/app/components/*.js`, `web/app/style.css`.
* **Serving:** `chibio-web` embeds `web/` in the binary for release builds
  (`rust-embed` or `include_dir`), so deploying stays one binary; a
  `--web-root` override serves it from disk for development (edit, reload).
  Precompressed assets, ETags. The new UI is served at `/`.
* **State:** one store of signals fed by the live stream (§5.1); pages and
  components read from it and call the API for actions.
* **Types (optional):** TypeScript declarations generated from the Rust API
  types (`ts-rs`), used through JSDoc; `tsc --checkJs --noEmit` as a
  development check where Node is available. Never needed to build or
  deploy.
* **Errors:** `ControlError` kinds map to messages (`resource_busy` →
  "controlled by …", `out_of_range` with the range, `clock_unconfirmed` →
  confirm dialog, `script` → the script's own message, e.g. the cycle's
  refusal).
* **Units and times:** experiment time as `d h:mm`, wall time local;
  tentative timestamps marked.

## 7. Work packages

Each package is a branch from `rust` (`rust-wp-ui-<n>-<topic>`), merged when
its done criteria hold. Rust parts are tested with `cargo test` against the
fake backend (`crates/chibio-web/tests`); UI parts are checked in a browser
against the full stack on the simulator (`chibio-supervisor --backend sim
--sim-reactors M0,M2`, DEVELOPMENT.md) with the checklist of the package;
the device test is the last package.

### Phase 1 — independent of the lifecycle change (only the small B7)

| WP | Content | Done when |
|---|---|---|
| U0 | **Remove the legacy UI and `/api/v1`** (done, `ec818a6`): the adapter (`legacy.rs`, `legacy_map.rs`, its tests), `templates/`, `static/`, docs/UI-ADAPTER.md; the v1 endpoints move to `/api/v2` unchanged as its starting point (nothing outside `chibio-web` uses them: `chibioctl` talks RPC); `webload.py` and the service file follow | the crate builds and its tests pass with `/api/v2` only |
| U1 | **API v2 core** (done) in `chibio-web`: `/api/v2/stream` (SSE; one shared poller for all browsers: health, per reactor status + variables + new records; full state on connect, deltas after; resync after lag), `GET /api/v2/state` (the same snapshot without streaming), `GET /api/v2/reactors/{id}` (aggregate) | tests: snapshot then deltas; one poll per tick however many subscribers; poller stops without subscribers; a reactor process down is reported, not fatal; new records arrive once, in order; reset of `seq` at a new experiment |
| U2 | **Frontend skeleton** (done): vendored libraries, embedding + `--web-root`, router, store fed by the stream, top bar, **System** page (S1–S6), **Overview** cards (O1–O3) | the page loads with no internet; two browsers see the same live state; System actions work on the simulator |
| U3 | **Reactor page, part 1** (done): Dashboard charts from the in-memory history + live samples (D1, D5), **Manual** (H1–H3, with filling / cleaning by pump and stirrer, H1a) and measurements (G1–G3, G5), Events from the stream (E1, E2 basic) | on the simulator: pumps and stirrer run by hand; outputs show their owner and are disabled while a script owns them; charts update live; measurements show results |
| U4 | **Experiments** (done): New / End experiment (X1, X2), Experiments page with CSV export, reactor names and notes (X3, X4, X6; needs B7) | create, rename reactors, write notes, end, export on the simulator |

Phase 1 does not touch starting or stopping reactors: that part of the UI
is built once, on the new model (phase 2).

### Phase 2 — adding reactors, controllers and calibration (needs B1, B2)

| WP | Content | Done when |
|---|---|---|
| U5 | **Setup and controllers** (done): reactor phases (§4.1), **Setup** and Add to experiment (R1, R2, R5), controller switches and All off (C0, C1), curated panels for cycle, thermostat, light, FP and custom programs (C2–C7), refusal messages shown as is | on the simulator: add a reactor → nothing on → thermostat on → light and a custom program on and off → All off; settings changed while a controller is off take effect when it is switched on |
| U5b | **Calibration** (done) tab and Start cycle (K1–K3, K4a, K4b) | on the simulator: calibrate (waits for temperature, settles, switches itself off) → Start cycle; cycle refused before calibration; cancel keeps the previous zero; the full workflow (§4.3) end to end |

### Phase 3 — generated controls, setup tools, history (needs B3–B6)

| WP | Content | Done when |
|---|---|---|
| U6 | **Generated controls** from metadata (C8) with labels, choices, groups, steps; curated layouts refined (needs B3) | a custom script's options appear with proper controls without UI code |
| U7 | **Setup tools**: library browser with declarations, validation before adding (R3) (needs B5) | errors with script line before adding |
| U8 | **History and events** (D2 done; E2 removed again, see §3.9; E3 open): chart time ranges and zoom (D2) (needs B4); Events page with filters and paging (E2 full) (needs B6); script status details (E3) | 24 h and whole-run charts without loading all records; events paged backwards |

### Phase 4 — device and retirement

| WP | Content | Done when |
|---|---|---|
| U9 | **Device test** on the Chi.Bio (following the device skill: test profile, short heater use, pumps only seconds), tablet check | the workflow of §4.3 runs on the device; `chibio-web` binary size and memory checked |

## 8. Decisions and open questions

Decided (user, 2026-12-09):

| # | Question | Decision |
|---|---|---|
| Q1 | Frontend stack | no build step (§6) |
| Q2 | Legacy page, adapter and `/api/v1` | removed on this branch (U0) |
| Q5 | Long-range charts (D2) | phase 3 (U8) |
| Q6 | Copy a setup to other reactors (R4) | not needed now |
| Q8 | Compare reactors on one chart (D4) | later, nice to have |
| Q9 | Inline custom scripts (R6) | later |
| Q10 | Manual heater (H4), authentication (Z5) | no; but manual pumps and stirring for filling and cleaning (H1a), disabled while a controller owns them |
| Q11 | Experiment notes (X6) | first version (U4, B7) |
| Q14 | Initial values | removed: settings are changed while a controller is off (UI-BACKEND.md B1.1) |
| Q15 | Sensor recording while no controller is on | not needed |
| Q16 | Events for an inactive controller | dropped |
| Q17 | The old one-shot OD calibration (`od.zero`, `calibrate_od`) | removed with B2 |
| Q18 | LEDF OD path | dropped for now |
| Q19 | Long-range history | ~~read by `chibio-web` directly from the experiment database~~ superseded by B9: one `experiment_history` call through the supervisor, then live `updates`; `chibio-web` does not read the database |
| Q13 | Run start/stop | removed: reactors are added to the experiment once; controllers are switched individually (UI-BACKEND.md B1) |
| Q7 | Bulk actions (O4) | not now; a small change later |
| Q12 | Multi-point calibration (K7) | no: calibration is on empty medium, then inoculate |

No UI questions are open.

Backend: nothing open; the contract changes of UI-BACKEND.md are signed off (user, 2026-12-09).
