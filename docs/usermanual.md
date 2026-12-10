# ChiBioSquared user manual

This manual is for people who run Chi.Bio reactors: growing cultures as
turbidostats or chemostats, watching them, and getting the data out. It
describes what you see and do. How the software works inside is in
[design.md](design.md); how to write your own control scripts is in
[controlscripts.md](controlscripts.md).

Contents: 1. Overview and concepts, 2. The web interface, 3. chibioctl,
4. Control scripts in brief, 5. Data and export, 6. Clock and time,
7. Safety behaviour the user should know, 8. System setup notes,
9. Troubleshooting.

## 1. Overview and concepts

### 1.1 What runs on the device

The Chi.Bio device holds up to eight reactors in numbered slots. One
computer controls all of them. ChiBioSquared runs on it as a few cooperating
programs; you rarely need to think about them, but their names show up in
the web interface:

| Program | What it does |
|---|---|
| HAL (`chibio-hal`) | The only program that touches the hardware. It enforces the safety limits (temperature, pump run times, stirrer start-up). |
| Reactor process (`chibio-reactor`) | One per reactor. Runs the controllers (scripts) of that reactor and records its data. |
| Supervisor (`chibio-supervisor`) | Starts and watches the others, owns experiments and the clock state. |
| Web service (`chibio-web`) | Serves the web interface on port 5000. |
| `chibioctl` | The command-line tool (section 3). |

The old (legacy) Python software and this software must never run at the
same time; the two systemd units conflict on purpose, so starting one stops
the other.

### 1.2 Concepts

**Reactor, slot and device ID.** A *slot* is a place on the device (`M0`,
`M1`, ...). Every reactor board carries its own permanent *device ID*. The
software identifies a reactor by its device ID, so a reactor keeps its data
and identity if you plug it into another slot. The slot is shown for
orientation only. You can also give a reactor a readable *name* (for example
"Strain A"); names belong to an experiment (section 2.5).

**Experiment.** An experiment is one run of the device: it has a name, a
start time, optional notes, and a set of reactors that took part. Everything
that is recorded belongs to the current experiment. There is at most one
current experiment at a time. Ending it is final: its data stays available
for export, but it cannot be resumed.

**Joining a reactor to an experiment.** A reactor takes part in an
experiment only after you *add* it (the web interface says "Add to
experiment", `chibioctl` says `join`). At that moment you choose which
control scripts the reactor gets for this experiment. The choice cannot be
changed afterwards. A reactor can be added at any time while the experiment
runs, and it stays in the experiment until the experiment ends. A reactor
that is not in an experiment can still be used by hand (manual control).

**Controllers (control scripts).** The things that actually run the culture
are small programs called control scripts, shown as *controllers* in the
web interface. The standard ones are:

* *Thermostat*: keeps the culture at a temperature (heater).
* *OD calibration*: measures the optical density (OD) zero point with a
  blank vial.
* *Cycle*: the once-a-minute measure-and-regulate cycle (OD measurement,
  turbidostat or chemostat regulation, pumps, stirring, fluorescence).
* *Light* and *C1* to *C6*: optional extras (section 4).

All controllers of a reactor are *switched off* when the reactor joins. You
switch each on or off as needed. A controller that is on *owns* the outputs
it drives (for example the cycle owns the stirrer and pumps 1 and 2); while
it owns an output nobody else can write it, not even by hand. Switching a
controller off puts its outputs in their safe state (heater off, pumps and
stirrer stopped). The cycle and the thermostat keep their regulation state
between runs, so switching them off and on again is harmless.

**Options and measured values.** Each controller has *options* (settings
you may change, for example the OD target or the temperature target) and
*measured values* (what it reports, for example the OD or the growth
rate). Options can be changed while the controller is on or off; a running
controller picks the change up at its next run. Some values are also
recorded into the experiment's data (section 5).

**Manual control.** On a reactor's Manual tab you can run the stirrer,
pumps and LEDs directly and take single measurements. Manual control is
for filling, cleaning and checking. Outputs you set by hand are *released*
(put in their safe state) when you press Release or All off, and
automatically about 10 seconds after you close the page (section 7).

**Calibration.** Optical density is computed from a raw laser reading and a
*zero*: the raw reading of a vial that holds only medium. The OD
calibration controller finds that zero. Each experiment starts uncalibrated;
the cycle will not start until the reactor is calibrated.

**Run state, device state, process state.** Three independent things are
shown as badges:

* *Process*: whether the reactor's program is running (System page).
* *Device*: the hardware state: `ready`, `absent` (not found in any slot),
  or `faulted` (present but unusable).
* *Run state*: `waiting for reactor`, `idle` (not in an experiment),
  `joined` (in the experiment) or `paused` (joined, but the device is
  absent or faulted; see section 7).

**Alerts.** The reactor reports problems as short messages (for example a
database write that failed). The Overview card shows the latest two.

**Clock confirmation.** The device has no battery-backed clock. After a
power-up its time is wrong until it synchronises over the network (NTP) or
someone confirms it. Until then the data carries provisional times
(section 6).

**Heater lock.** If the culture gets too hot the hardware layer switches
the heater off and refuses to heat again until the temperature has dropped
(section 7).

### 1.3 A typical session

```mermaid
flowchart TD
    A[New experiment] --> B[Add each reactor<br/>Setup tab: choose scripts]
    B --> C[Fill vial with blank medium<br/>switch Thermostat on]
    C --> D[Calibration tab:<br/>Start calibration]
    D --> E{Calibrated?}
    E -- no --> D
    E -- yes --> F[Inoculate the vial<br/>set options, Start cycle]
    F --> G[Monitor on Dashboard and Overview]
    G --> G
    G --> H[End experiment]
    H --> I[Experiments page:<br/>export CSV, edit notes]
```

## 2. The web interface

### 2.1 Opening it

Open `http://<device-address>:5000/` in a browser on any computer in the
same network. The web service listens on all addresses, port 5000. There is
no login: anyone who can reach the port can control the reactors, so keep
the device on a trusted network.

The page needs a modern browser with JavaScript. It keeps one live
connection to the device and updates itself; if the connection drops the top
bar shows "Connection lost - reconnecting..." and the page recovers by
itself. The web service can be restarted without affecting running
experiments.

The control stack and the web service are two systemd units,
`chibio-control.service` and `chibio-web.service`. Both start at boot.

### 2.2 The top bar and navigation

The bar at the top is on every page:

| Element | Meaning |
|---|---|
| Chi.Bio logo | Goes to the Overview. |
| Overview, Experiments, System | The three main pages. |
| Experiment name, age, **End experiment** | The current experiment. Click the name to open the Experiments page. |
| "No experiment" and **New experiment** | Shown instead when there is no current experiment. |
| Clock badge | "Clock synced" or "Clock confirmed" (green), or the button **Clock unconfirmed - confirm** (section 6). |
| System badge | "System OK", "HAL unhealthy", "HAL down", "N process(es) down" or "Supervisor unreachable". Click for the System page. |
| "Connecting..." / "Connection lost" | State of the live connection. |

Under the bar there is one tab per reactor (its name, or "Reactor M0" if it
has none). Clicking a tab opens that reactor's page.

### 2.3 Overview

The Overview shows one card per reactor and a one-line summary ("3
reactors"). Problems appear as coloured banners above the cards:

* the reactor process does not respond,
* the device is faulted or absent,
* the reactor is paused (with the reason),
* the last run of a controller (script) failed, with its error message. This
  is a diagnostic: the controller stays on and is run again at its next
  event; the banner disappears after its next successful run. A controller
  that cannot work keeps showing it; switch it off if you want it to stop.

Each card shows the reactor's name and slot, badges for its device and run
state, the latest OD (with the target, if the cycle is set up), the IR
temperature (with the temperature target) and the growth rate, two small
trend lines (OD and IR temperature), a dot per controller (green: on, red:
its last run failed, with the calibration status next to `od_calibration`) and the last
two alerts. Clicking a card opens the reactor; a reactor that is not in the
experiment opens its Setup tab and says "Not in the experiment".

Note: OD and growth rate show 0.000 until the cycle has produced its first
value (see Troubleshooting).

If no reactor is found the Overview says so and offers **System -> Rescan**
(section 2.9).

### 2.4 Starting an experiment

1. Click **New experiment** in the top bar (or on the Experiments page).
2. Enter a *name* (1 to 200 characters). The folder name on disk is derived
   from it. Optionally enter *notes* (strain, medium, settings; up to
   64 KiB).
3. If the clock is not trusted the dialog shows the browser time next to the
   device time and the button reads **Confirm time and create**: creating
   the experiment then sets the device clock to your browser's time (section
   6). Check that your computer's clock is right first. Otherwise the button
   reads **Create**.

An experiment can only be created while no other is current. A new
experiment starts with all reactors out of it (nothing is recorded yet).

### 2.5 Adding a reactor to the experiment (Setup tab)

Open the reactor's tab, then **Setup**.

* Without a current experiment the tab sends you to the Experiments page.
* Otherwise it lists the available scripts as check boxes: a *Standard set*
  (Thermostat, OD calibration, Cycle; preselected) and *More scripts*
  (Light, the custom programs C1 to C6, and any scripts you added, section
  4). A script that does not load shows its error and cannot be selected.
* The backend checks the selection as you tick: errors (for example a
  script that needs another script that is not selected, or two scripts that
  would drive the same output) block the button; warnings are shown but do
  not block.
* **Add to experiment** asks for confirmation. This is done once per
  experiment and the set of scripts cannot be changed afterwards. All
  controllers start switched off, and the page moves on to the Controllers
  tab.

After joining, the Setup tab shows the fixed list of scripts and where each
came from.

*Rename.* The **Rename** button in the reactor's header sets a readable name
(up to 40 characters; empty means "use the slot"). The name is stored with
the experiment, so it needs a current experiment. The Experiments page also
has a name field per reactor.

### 2.6 Calibrating the OD (Calibration tab)

The calibration finds the zero of the OD scale for this reactor in this
experiment. Do it once per experiment, with the vial and the medium you will
use.

1. Fill the vial with sterile medium (OD 0; if you use a medium of known
   OD, enter it under **OD of the medium**). Put the vial in and check the
   stirrer.
2. On the **Controllers** tab set the Thermostat's *Target temperature* and
   switch the Thermostat on. The calibration waits until the temperature has
   settled (within 0.5 C of the target for 5 minutes); without the
   thermostat it would wait forever.
3. On the **Calibration** tab press **Start calibration**. The card
   "Calibration running" shows the status ("waiting temperature", then
   "measuring"), the readings taken, their mean, standard error and drift.
   The script measures every 30 seconds and finishes by itself when the last
   10 readings agree to within 0.3 % (both the scatter and the drift). That
   takes at least five minutes after the temperature has settled.
4. When done, the card "Calibration of this experiment" shows **Calibrated**
   with the zero and the experiment time of the calibration.
   **Cancel the calibration** stops it and keeps the previous zero, if any.
   **Start new calibration** recalibrates.

The tab also offers the calibration *Settings* (OD of the medium, settling
tolerance, readings that must agree, measurement interval) and **Measure OD
now**, which takes one OD reading and shows the raw value and, if
calibrated, the OD.

Then inoculate the vial and press **Start cycle** on the same tab (or switch
the Cycle on under Controllers). If the reactor is not calibrated the server
refuses: "OD not calibrated in this experiment: run the calibration first".
The refusal protects you from a run with a meaningless OD.

### 2.7 Controllers tab: switching controllers on and setting options

The Controllers tab has one panel per script. Each panel shows:

* the script's title and name, its state badge, and an on/off switch,
* its *options* as input fields (numbers, tick boxes, drop-down lists), with
  unit, allowed range and a short description; changes are written when you
  leave the field or press Enter,
* *measured values* as a read-only table (for example "At target" for the
  thermostat),
* an **Advanced** section for rarely changed options.

The state badge shows the script's state: `inactive` (off), `idle` or `in
handler` (on, waiting or working). When the last run of a controller failed
(an error, or it took longer than allowed) the card shows the error message
in a banner. This is only a notice: the controller stays on, keeps its
outputs and is run again at its next event; the banner goes away after its
next successful run. If a controller keeps failing and should stop, switch
it off. In the rare case that a controller gets stuck for good, the reactor
process saves its data and restarts itself; the experiment resumes where it
was (the controllers that were on are on again).

The OD calibration has no switch here; it is run from the Calibration tab.

**All off** (top of the tab) switches every controller off and puts all
outputs in their safe state; the reactor stays in the experiment.

Setting up a typical turbidostat:

1. Thermostat: set *Target temperature* (default 37 C; see section 7 for
   the limit), switch on.
2. Calibrate (section 2.6).
3. Cycle: *Mode* `turbidostat`, *OD target*, *Culture volume*, stirring
   level; switch on (or Start cycle).

The options of the standard controllers are described in section 4.

### 2.8 Dashboard: watching a reactor

The Dashboard tab (the default) shows:

* a row of current values: OD, OD target, growth rate, temperatures (IR =
  culture, internal, external), temperature target, stirring, and the
  experiment time;
* range buttons **Last hour**, **Last 6 h**, **Last 24 h**, **Whole run**
  (times are experiment time, hours from the start). Drag across a chart to
  zoom in; **Reset zoom** goes back and the view follows "now" again;
* charts: *Optical density* (with target), *Growth rate*, *Temperatures*
  (with target), *Heater* (duty) and *Pumps*. A chart appears once its
  values have been recorded.

The chart data come from the experiment's records: older data is averaged
into buckets, the newest values are live. A yellow banner says "Some times
are provisional" while the clock has not been confirmed (section 6).

### 2.9 Manual control (Manual tab)

Use this tab to fill and clean the vial, test a pump or LED, or take a
measurement. It works whether or not the reactor is in an experiment.

* **Filling and cleaning**: *Stirring* (Off / On (0.5); *Other level* under
  the drop-down), *Pump 1 (feed)* and *Pump 2 (waste)* (Forward, Reverse,
  Stop; *Continuous rate* for partial rates).
* **Pumps 3 and 4**, and **LEDs** (white (virtual), LED A to I) with
  sliders that write when released.
* **Measurements**: *Temperatures*, *Measure OD*, *Measure spectrum* (gain
  and steps), *Measure FP* (fluorescence: LED, base and emission bands,
  gain; the LED is on only briefly).

Rules you will notice:

* Each output shows who holds it: *free*, *controlled by <script>* (locked;
  switch that controller off first on the Controllers tab), *manual (this
  page)* or *manual (another page)*.
* Outputs you set belong to this browser page until you press **Release**
  (per output) or **All off** (all of them). The heater, UV and laser have
  no controls here.
* **Outputs are released when the page closes.** The page keeps its manual
  session alive while it is open. If you close the tab, lose the network or
  the browser crashes, the reactor puts the outputs in their safe state about
  10 seconds later (a pump finishes the run it is in; the stirrer and LEDs
  go off). A pump left running by hand never runs on indefinitely.
* Stirring starts with a short spin-up burst; normal use is 0.5.

### 2.10 Experiments page

The page lists the current experiment and past ones.

*Current experiment card*: name, creation time, age, folder name, clock state
at creation, **End experiment**, an editable *Notes* box (**Save** or
Ctrl+Enter; up to 64 KiB), and a table of its reactors with the name in
this experiment (**Save**) and a **CSV** download. Tick *Include unresolved
data* to also download rows whose time could not be corrected (section 6).

*Past experiments*: name, created, ended, duration, number of reactors, a
CSV link per reactor, and notes with an **Edit** button. Notes of past
experiments can still be edited.

### 2.11 Ending an experiment

Click **End experiment** (top bar or Experiments page). The dialog lists the
reactors that are part of it and warns about reactors with controllers on:
they are switched off and their outputs go safe. Ending cannot be undone;
data stays available for export. Afterwards all reactors are idle (not in an
experiment) and you may start a new experiment.

There is no pause button. A reactor pauses by itself when its device is
absent or faulted and resumes by itself when the device is back
(section 7). To stop regulating without ending, switch the controllers off
(**All off**).

The reactor's phases as the web interface names them:

```mermaid
stateDiagram-v2
    state "waiting for reactor" as waiting
    [*] --> waiting: reactor process starts
    waiting --> idle: device ready, not in an experiment
    waiting --> joined: device ready, resumes the experiment
    idle --> joined: Add to experiment
    joined --> paused: device absent or faulted
    paused --> joined: device ready again
    joined --> idle: End experiment
    paused --> waiting: End experiment
```

Within *joined*, each controller is independently inactive or on (idle or in
handler).

### 2.12 System page

The System page is for the health of the device itself.

| Card | Shows |
|---|---|
| HAL | Backend (real hardware or simulator), version, *Safety profile* (a yellow "TEST safety profile" badge for the reduced test limits), set-point limits, heater cut-off, maximum heater duty and stirring, bus state and error counters, *Watchdog* (kicking or not) and uptime. |
| Clock | Device time, NTP state, last confirmation and a **Confirm time** button. |
| Slots | For each slot: empty, a device ID (with the reactor's name), "duplicate ID" or "unidentified". A "stuck" badge means a hardware operation does not return. |
| Processes | HAL and reactor processes with their state (`running`, `starting`, `restarting (attempt n, in x s)`, `stopped`) and a **Restart** button per reactor. A restart stops that reactor's running scripts and restores them afterwards. |
| Actions | **Rescan slots** (up to 35 s, finds newly plugged-in reactors; the device is also rescanned every minute by itself), **Reset fault** for each faulted reactor and **Reset heater lock** for each locked reactor (section 7). |
| Versions | Supervisor and HAL versions and uptime. |

Banners at the top say when the HAL is down or when the test safety profile
is active.

## 3. chibioctl

`chibioctl` is the command-line tool for the same tasks, run in a shell on
the device. It talks to the running programs through their sockets. Use it
for scripting, for work over ssh without a browser, and for the few things
only it can do (section 3.4).

### 3.1 Basics

```sh
chibioctl --socket-dir /run/chibio status
```

* `--socket-dir DIR` (or the environment variable `CHIBIO_SOCKET_DIR`):
  where the programs' sockets are. The systemd units use `/run/chibio`; the
  default without either is `/tmp/chibio`, so on the device set
  `export CHIBIO_SOCKET_DIR=/run/chibio` once per shell.
* `--json`: machine-readable output for any command that prints a result.
* `--no-test-limits`: see section 3.5.
* `--help` after any command lists its options.

A `<DEV>` argument names a reactor by slot (`M0`), device ID, or by its
readable name in the current experiment. Durations are written like `90s`,
`30m`, `6h`, times as epoch milliseconds or `2026-12-09T12:00:00Z`.
Variables are written `namespace.name`, for example `cycle.od_target`.
Values are parsed as `true`/`false`, integer, number or text.

### 3.2 Commands

**Overview and system**

| Command | Does | Example |
|---|---|---|
| `status` | HAL, clock, experiment and reactors in one view | `chibioctl status` |
| `reactors` | Table of reactors: device ID, slot, name, device state, process, run state | `chibioctl reactors` |
| `health` | Full system health as JSON | `chibioctl health` |
| `rescan` | Rescan the slots now (new devices get a process) | `chibioctl rescan` |
| `time status` | Clock trust, NTP state, last confirmation | `chibioctl time status` |
| `time confirm TIME` | Confirm the clock (section 6) | `chibioctl time confirm $(date +%s%3N)` |

**Experiments** (`experiment`, alias `exp`)

| Command | Does | Example |
|---|---|---|
| `experiment create NAME [--confirm-time TIME]` | Start an experiment (needs a trusted clock, or `--confirm-time`) | `chibioctl exp create "Growth curve"` |
| `experiment current` | Show the current experiment | `chibioctl exp current` |
| `experiment list` | All experiments, newest first | `chibioctl exp list` |
| `experiment end` | End the current experiment (switches every controller off) | `chibioctl exp end` |
| `experiment notes [TEXT] [--file PATH] [--clear] [--experiment FOLDER]` | Show or set notes (`--file -` reads stdin) | `chibioctl exp notes "LB, 37 C"` |
| `experiment name DEV NAME` / `--clear` | Name a reactor in the current experiment | `chibioctl exp name M0 "Strain A"` |
| `experiment history DEV --names VAR ... [--experiment FOLDER] [--from S] [--to S] [--max-points N]` | Min, mean, max per time bucket of recorded variables (works for ended experiments) | `chibioctl exp history M0 --names cycle.od` |

**One reactor** (`reactor <DEV> ...`)

| Command | Does | Example |
|---|---|---|
| `status` | Run state, whether joined, experiment time, last checkpoint, heater lock, scripts with failures and last error, alerts | `chibioctl reactor M0 status` |
| `vars [--all] [--prefix P]` | Variables with value, unit, kind and owner | `chibioctl reactor M0 vars --prefix cycle` |
| `join [--std] [--script NAME=lib:PATH] [--script NAME=FILE] [--config FILE]` | Add the reactor to the experiment. Without options: the standard set (thermostat, od_calibration, cycle). `lib:PATH` takes a script from the library, `FILE` a file | `chibioctl reactor M0 join --std` |
| `set NAME VALUE` | Write an option or a controller's writable value | `chibioctl reactor M0 set cycle.od_target 0.6` |
| `activate SCRIPT` / `deactivate SCRIPT` | Switch a controller on or off | `chibioctl reactor M0 activate thermostat` |
| `all-off` | Switch every controller off | `chibioctl reactor M0 all-off` |
| `measure temps` / `measure od [N]` | One measurement (N laser readings, 1 to 10) | `chibioctl reactor M0 measure od` |
| `history --names VAR ...` | Like `experiment history`, for the live run | `chibioctl reactor M0 history --names cycle.od --from 3600` |
| `records [--tail] [--follow] [--limit N] [--kind K] [--event E] [--source S]` | The reactor's data stream: samples and events (`--follow` keeps polling) | `chibioctl reactor M0 records --tail --follow` |
| `updates [--after SEQ] [--names VAR]` | Live variable updates after a sequence number | `chibioctl reactor M0 updates --names cycle.od` |
| `script-state SCRIPT` | A script's saved state as JSON | `chibioctl reactor M0 script-state cycle` |
| `restart` | Restart the reactor's process (through the supervisor) | `chibioctl reactor M0 restart` |

Manual control from the shell: `reactor <DEV> set stir.level 0.5` writes a
*raw* variable (an output) in a manual session. The session ends about 10
seconds after the command returns, and the output goes safe. Add `--hold` to
keep it alive until Ctrl-C, which releases it:

```sh
chibioctl reactor M0 set stir.level 0.5 --hold
```

`reactor <DEV> release SESSION RESOURCE` gives back a resource of a session
by hand (`--session ID` on `set` lets several commands share a session).

**Data**

| Command | Does | Example |
|---|---|---|
| `export [--experiment FOLDER] [--device DEV ...] [--include-unresolved] [--data-dir DIR]` | Write the CSV files (section 5). Default: the current experiment, else the newest. | `chibioctl export` |

**Hardware diagnostics** (`hal ...`, talk to the HAL directly)

| Command | Does |
|---|---|
| `hal devices` / `hal health` / `hal scan` | Devices with state, leases and outputs; HAL health (JSON); a scan |
| `hal info DEV` / `hal temps DEV` | A device's information; its three temperatures |
| `hal reprobe SLOT` | Probe one slot again |
| `hal all-off DEV` | Switch every output of a device off |
| `hal reset-fault DEV` / `hal reset-heater-lock DEV` | Same as the System page actions (section 7) |

### 3.3 A complete example

```sh
export CHIBIO_SOCKET_DIR=/run/chibio
chibioctl exp create "Growth curve"
chibioctl reactor M0 join                  # thermostat, od_calibration, cycle
chibioctl reactor M0 set thermostat.target 35
chibioctl reactor M0 activate thermostat   # then wait: status thermalized
chibioctl reactor M0 activate od_calibration
chibioctl reactor M0 vars --prefix od_calibration     # calibrated: true
chibioctl reactor M0 set cycle.od_target 0.6
chibioctl reactor M0 activate cycle
chibioctl reactor M0 history --names cycle.od
chibioctl exp end
chibioctl export
```

### 3.4 What only chibioctl can do

* **`script test FILE --sim DURATION`**: run a control script on the built-in
  simulator in virtual time, with no hardware, and print its records and
  failures. Exit code 1 if it failed. Options: `--name`, `--with-std`
  (attach thermostat and cycle), `--lib std/light.rhai` (more library
  scripts), `--script-dir`, `--init VAR=VALUE`, `--temp C`, `--seed N`,
  `--records N`. See [controlscripts.md](controlscripts.md), "Testing a
  script".
* **`checkpoint DEV [--experiment F] [--data-dir D]`**: print a reactor's
  saved controller state as JSON (read directly from the database; no
  supervisor needed).
* **`export --data-dir DIR`**: export an experiment from a copy of the data
  directory on another machine, without the device running.
* **`sim inoculate DEV OD`**: set the OD of a *simulated* vial (works only
  against the simulator).
* **`sim snapshot DEV`**, **`fault inject TARGET KIND... | --json-spec J`**,
  **`fault clear [ID]`**, **`fault list`**: inspect the true state of a
  simulated reactor and inject faults into the simulated hardware (for
  testing; the real HAL refuses them). `fault inject --help` lists the
  kinds.
* Joining with your own script file (`join --script NAME=FILE`) and a run
  configuration file (`--config`).
* Reading and following the raw data stream (`records`, `updates`).
* Setting options that the web interface does not expose, such as
  `od_calibration.stir_level`.

### 3.5 Test limits

While the device runs with the test safety profile (the default of the
installed service, section 7), `chibioctl` itself refuses a few things when
it drives outputs: no direct write to `heater.*`, `pump*` or `uv.*`; no
temperature set-point above 35 C; no stirrer, LED or laser level above 0.5;
and no activation of a heater-owning script outside the test profile.
`--no-test-limits` lifts these, and is refused unless the HAL runs the
production safety profile.

## 4. Control scripts in brief

A control script is a short text file (extension `.rhai`) that tells a
reactor what to do over time: read a sensor, decide, write an output. You do
not need to write one to run experiments; the standard set covers a
turbidostat or chemostat. How to write one is in
[controlscripts.md](controlscripts.md).

### 4.1 Where scripts live

The scripts the web interface offers are the `.rhai` files below the
*script directory* of the device, `/root/chibio/scripts/` with the installed
service. The files are searched up to three directory levels deep. Shipped
with the software:

| File | Controller |
|---|---|
| `std/thermostat.rhai` | Thermostat (standard set) |
| `std/od_calibration.rhai` | OD calibration (standard set) |
| `std/cycle.rhai` | Cycle (standard set) |
| `std/light.rhai` | Light |
| `std/custom/c1.rhai` to `c6.rhai` | Custom programs C1 to C6 |

To add a script of your own, copy a `.rhai` file anywhere under that
directory, for example `/root/chibio/scripts/mine/pulse.rhai`. The file
name (without `.rhai`) becomes the script's name, so use lower-case
letters, digits and underscores, starting with a letter. It then appears
under *More scripts* on the Setup tab of every reactor that has not joined
yet. When a reactor joins, a copy of the script is stored with the
experiment; changing the file later does not affect experiments in
progress. Use `chibioctl script test` to try a new script on the simulator
first.

### 4.2 Thermostat

Keeps the culture at the target temperature with the heater: a PI controller
(with a feed-forward term for the cooling by incoming medium) that runs
every 30 seconds on the IR (culture) temperature. It reports *At target*
(`thermalized`): the smoothed temperature has been within 0.5 C of the
target for 5 minutes. From a cold start expect the culture to reach the
target in about 7 minutes and to be at target after about 15 to 20 minutes.

| Option | Meaning |
|---|---|
| Target temperature | Culture temperature, default 37 C, range 0 to 50 C; the safety limit (section 7) caps it, 35 C in the test profile. |

If the IR sensor gives no usable reading, the heater power decays to zero
over at most 25 minutes rather than staying on.

### 4.3 OD calibration

Measures the OD zero (section 2.6). Options: *OD of the medium* (default 0),
and in *Advanced*: *Settling tolerance* (0.003), *Readings that must agree*
(10), *Measurement interval* (30 s) and *Stirring level* (0.5). It keeps the
stirrer on between readings and turns itself off when finished. The result
(`zero`, `calibrated`, `calibrated_at`) lives for the whole experiment,
including restarts; a new experiment starts uncalibrated.

**Why the cycle refuses to start uncalibrated.** The OD is computed from the
raw laser reading and the zero of the vial. With no zero the computed OD
would be wrong, and the turbidostat would regulate to a wrong value. The
cycle therefore refuses to be switched on until the calibration has
succeeded in this experiment.

### 4.4 Cycle

Every 60 seconds: the stirrer stops for 5 seconds, the OD is measured (the
mean of 4 laser readings), optionally fluorescence is measured, the
regulation sets pump 1 (feed) and pump 2 (waste), pump 2 pumps the excess
out, and stirring resumes. The next cycle starts after the pump-out and a
minimum mixing time. Main options:

| Option | Meaning |
|---|---|
| Mode | `turbidostat`: pump 1 is adjusted every cycle to hold the OD at the *OD target* (default 0.5). `chemostat`: pump 1 runs at the fixed rate *Chemostat pump 1 rate*, pump 2 follows. `off`: measure only, no pumping. |
| OD target | The OD set-point (writable value, default 0.5). |
| Chemostat pump 1 rate | Pump 1 rate in chemostat mode (0 to 1). |
| Zigzag, Zigzag width | Off by default. When on, the OD target is alternated within a band of plus or minus *width* (default 0.04) around the target; this lets the cycle estimate the growth rate (reported as *Growth rate*, 1/h). |
| Culture volume | Volume in ml (default 20); the regulation uses it to size the pump rate. |
| Stirring, Stirring level | Stirring on and level (default 0.5). |
| Mixing time before a cycle | Minimum stirring (default 20 s) between a pump-out and the next cycle. Advanced. |
| Pump 1 / 2 direction | +1 forward, -1 reverse. Advanced. |
| FP 1, FP 2, FP 3 groups | Optional fluorescence measurements per cycle: *enabled*, the LED, a base band and two emission bands (second may be OFF) and the gain. FP 1 defaults to LED B and bands nm510 and nm550, FP 2 to LED D (nm583, nm620), FP 3 to LED E (nm620, nm670). |

Measured values: OD, Growth rate, the fluorescence values (base, emission 1
and 2 per FP), and the cycle number. The OD, OD target, pump rates, growth
rate and fluorescence values are recorded each cycle.

Legacy behaviour that is kept on purpose: pump 1 stays off for the first 3
cycles; every fifth cycle flushes pump 2; and after cycle 15 a cycle stops
both pumps if pump 1 has not run in the last ten cycles.

### 4.5 Light and the custom programs

* **Light**: switches one chosen LED (or the laser) on from the end of each
  measurement until the next cycle starts. Options: *Light on*, *LED*
  (LED A to G or LASER650, default LED D), *Intensity* (default 0.1).
  Needs the cycle.
* **C1: optogenetic control**: keeps the fluorescence ratio of FP 1 at a
  set-point by switching a green (LED D) and a red (LED F) LED. Needs the
  cycle with FP 1 enabled. Do not use it together with Light.
* **C2, C3: UV growth-rate control**: UV dose as integral control of the
  growth rate; C3 adds a second integrator and an exponential output map.
  Need the cycle with zigzag on.
* **C4: exponentially increasing UV**; **C5: UV dosing with doubling dose**
  every 300 cycles; **C6**: like C5 with the doubling capped at three
  times.

These are ports of the legacy custom programs; their options are shown on
the Controllers tab like those of any script.

## 5. Data and export

### 5.1 Where data is stored

Everything lives under the data directory, `/root/chibio` on the device:

```
/root/chibio/
  state/current_experiment.json      which experiment is current
  state/time_confirmation.json       a clock confirmation of this boot
  experiments/
    2026-12-08T15-30-00_growth-curve/   creation time (UTC) and the name
      experiment.sqlite                 the experiment's database
      export/                           CSV files, written on request
  scripts/                              the script directory (section 4.1)
```

The experiment folder name is the creation time in UTC plus the experiment
name with unusual characters replaced by `-` (at most 64 characters); a
number is appended if the name is taken. Everything about an experiment is
in its one database file: the run configuration of each reactor, the data
records, the saved controller state (checkpoints) and the notes. Data is
committed about once a minute per reactor.

### 5.2 CSV export

Export from the Experiments page (the **CSV** links) or with
`chibioctl export`. Both write one file per reactor of the experiment,
`export/<name>.csv`, named after the reactor's name in the experiment (or
its device ID), plus `export/notes.txt` with the experiment's notes. A new
export overwrites the old files. It is safe while the experiment runs.

Each row is one *sample*: the values recorded together at one moment, for
example at the end of a cycle. The columns, in order:

| Column | Meaning |
|---|---|
| `reactor` | Name of the reactor in the experiment, or its device ID |
| `device_id` | Permanent device ID |
| `seq` | Record number (increases by one per record, per reactor) |
| `time_utc` | Wall-clock time, ISO 8601 with milliseconds and `Z` |
| `t_wall_ms` | The same as milliseconds since 1970 |
| `t_exp_s`, `t_exp_h` | Experiment time in seconds and in hours |
| `segment` | Counts restarts of the reactor process (0, 1, ...); a new segment starts after every restart or power cut |
| `tentative` | `1` if the time is provisional (not yet corrected), else `0` |
| `slot` | Slot at the time of recording |
| `source` | Who recorded the row: a script name, or the runtime |
| then one column per recorded value | Sorted by name; empty where a row has no value |

The value columns are variable names such as `temp.ir`, `temp.internal`,
`temp.external`, `heater.duty`, `stir.level`, `pump1.rate` to `pump4.rate`,
`thermostat.target`, and the values the scripts record, written as
`<script>.<name>`, for example `cycle.od`, `cycle.od_target`,
`cycle.growth_rate`, `cycle.pump1`, `cycle.pump2` and `cycle.fp1_emit1`.
Which columns exist depends on the controllers used. The format: comma
separated, decimal point, `\n` line ends, text in quotes where needed. Rows
whose time could not be corrected are left out unless you ask to include
unresolved data (section 6).

### 5.3 Copying data off the device

Copy the export folder, or the whole experiment folder, with `scp` or
`rsync`:

```sh
scp -r root@<device>:/root/chibio/experiments/<folder>/export .
```

The database `experiment.sqlite` can be copied too. For an experiment that
is still running, do not copy the file by itself (a copy of a database in
use can be inconsistent); export CSV instead, or copy it after the
experiment has ended. A copied data directory can be exported on another
machine with `chibioctl export --data-dir DIR`.

### 5.4 Reading the database yourself

The database is an SQLite file, readable with any SQLite tool of version
3.37 or newer (the device has no `sqlite3` program; use your own computer).
Open it read-only and keep transactions short and closed; a reader that
leaves a transaction open stops the write-ahead log from shrinking.

```sh
sqlite3 -readonly experiment.sqlite \
  "SELECT * FROM samples WHERE variable = 'cycle.od' ORDER BY device_id, seq;"
```

`samples` is a view with one row per recorded value; its times are as
recorded (clock corrections are applied by the CSV export). Never write to
the file: the reactors rely on its contents. The saved controller state is
compressed inside the database; `chibioctl checkpoint` prints it readable.

## 6. Clock and time

**There is no usable clock at power-up.** The device has no battery-backed
clock, so after a boot its time is wrong until it synchronises over the
network (NTP) or you confirm it.

* **Synced**: NTP reports synchronisation. Nothing to do.
* **Confirmed**: you confirmed the time. The device's clock is then *set*
  to the time of your browser (or the value given to `chibioctl time
  confirm`), so check that it is correct.
* **Unconfirmed**: neither. The top bar shows **Clock unconfirmed -
  confirm**.

Confirm from the top-bar button (the dialog compares browser and device
time and offers **Use this browser's time**), from the System page's
**Confirm time**, while creating an experiment (section 2.4), or with
`chibioctl time confirm`. A confirmation only does something while the clock
is unconfirmed. A confirmation made by a user survives a restart of the
software, but not a reboot.

**What the clock affects.** A new experiment can only be created with a
trusted clock (hence "Confirm time and create"). Nothing else waits for the
clock: a running experiment continues through a power cut and a reboot even
while the clock is unconfirmed.

**Provisional times and their correction.** *Experiment time* counts from
the start of the experiment. After a restart with an untrusted clock the
software cannot know how long it was down, so it assumes no gap and marks
the new data *tentative* (`tentative = 1`, and the Dashboard banner). When
the clock becomes trusted, it computes the real gap and stores a correction;
the original timestamps are never rewritten, and the CSV export and the
charts apply the correction when they read the data. Experiment time then
includes the time the device was down. If a restart happened more than once
before the clock was trusted, an earlier gap cannot be reconstructed: those
rows are *unresolved*, skipped by the export unless you tick *Include
unresolved data* (or pass `--include-unresolved`), and marked `tentative`
when included.

If NTP later corrects a user-confirmed clock by more than 2 seconds, the
step is logged; data is not changed.

## 7. Safety behaviour the user should know

The hardware layer (the HAL) enforces the limits whatever a script or user
asks. Details are in [hal.md](hal.md), "Safety profiles and actuator
envelope" and "Thermal interlock".

**Temperature limit.** The temperature target cannot be set above the
profile's cap, in the web interface, `chibioctl` or scripts alike. The
installed service starts the HAL in the *test* safety profile (cap 35 C,
cut-off 36 C; the System page shows "TEST safety profile"). A production
profile (cap 50 C, cut-off 52 C) needs a HAL configuration file and is a
deliberate step.

**Over-temperature and the heater lock.** While the heater is on, the HAL
reads the IR temperature every 2 seconds. If three consecutive good readings
exceed the cut-off, the heater is switched off at once and *locked*: any
request to heat is refused. The lock clears by itself once the temperature
has fallen 2 C below the cut-off (34 C in the test profile). If you need to
clear it earlier, use **Reset heater lock** on the System page
(or `chibioctl hal reset-heater-lock DEV`): it takes a fresh reading and
clears the lock only if the temperature allows; otherwise it changes nothing.
Find the cause (a stuck heater, a missing vial, a broken sensor) before
resetting. Restarting the HAL forgets the lock.

**The heater must keep being asked for.** A heater setting expires after at
most 30 seconds (test profile; 120 s production) unless it is renewed, and
the reactor process renews it only while the controller is healthy. If the
process, the controller or the device connection dies, the heater switches
itself off.

**Outputs go off when a controller stops.** Switching a controller off
(its switch, **All off**, ending the experiment) puts the outputs it owned
in their safe state. A controller that fails is stopped the same way.
Outputs set by hand go safe about 10 seconds after the browser page that
set them closes (section 2.9).

**Stirring and pumps.** The stirrer always starts with a short spin-up burst
and tests use 0.5. Pump runs are limited to 300 seconds per run.

**Power cut or software crash: experiments resume.** All data and the
controllers' saved state are on disk (committed about once a minute). After
a power cut the device boots, the supervisor starts, and every reactor that
was part of the experiment resumes it by itself: it opens a new segment of
the data, re-applies the outputs, and restarts the controllers that were on
(their saved state is restored; the OD calibration is kept). You lose the
data of the last minute or so before the cut (more if the file system
delays writes, section 8), and there is a gap in the data for the time the
device was down. The clock is unconfirmed after a boot unless NTP is
available (section 6). If a single process crashes, the supervisor restarts
it with a growing delay (System page: "restarting (attempt n, in x s)") and
it resumes the same way. If the supervisor itself crashes, systemd restarts
it and it takes over the still-running HAL and reactor processes.

**Unplugging and replugging a reactor.** A reactor that disappears is shown
as `absent`; its run state is `paused` and the Overview shows a banner. Its
controllers are paused with their state kept, and its outputs go safe by
themselves. Plug it back in, into any slot, and the reactor resumes. Press
**Rescan slots** to find it at once, otherwise the next automatic scan does
(within a minute). A `faulted` device (for example after a bus error or
moisture on the reactor's connector) is unusable until the fault is cleared:
press **Reset fault** on the System page (or `chibioctl hal reset-fault
DEV`) once the cause is fixed. If a reactor jams the bus while its heater is
on, the HAL switches the heater off at once and, if that does not work,
briefly power-cycles all reactors; experiments continue afterwards.
Details: [hal.md](hal.md), "Faults and recovery".

## 8. System setup notes

### 8.1 Reducing flash writes: ext4 commit interval and dirty page expiry

*Recommendation:* on the controller's root file system, raise the ext4
journal commit interval to about 2 minutes, and the kernel's dirty page
expiry to match:

* `/etc/fstab`: add `commit=120` to the root file system's options (the
  default is 5 s), for example `rw,noatime,commit=120,errors=remount-ro`;
  then `mount -o remount /` or reboot.
* `/etc/sysctl.d/90-chibio.conf`: `vm.dirty_expire_centisecs = 12000`
  (default 3000, that is 30 s); then `sysctl --system`.

*Why.* The experiment database (SQLite, WAL mode, `synchronous=NORMAL`) does
not `fsync` on commit, but the kernel writes dirty pages to the eMMC anyway:
ext4 commits its journal every 5 s (in `data=ordered` mode together with the
data of newly allocated blocks), and the page cache writes out pages older
than 30 s. Every reactor commits once a minute, so each commit currently
reaches the flash within seconds. With 2 minutes, consecutive commits that
change the same database pages are merged in RAM before they are written,
which reduces the write volume and the wear of the eMMC (see
[design.md](design.md), "Experiments and data").

*Cost.* Both settings apply to the whole system: a power cut or kernel crash
loses up to about 2 minutes of everything written on the device (the
experiment database, logs, system files) instead of about 5 to 30 s. A crash
of a Chi.Bio process loses nothing extra, since the data is already in the
page cache. The experiment database is not corrupted by this; at worst its
last commits are lost.

*Not applied by default.* These are system settings outside `/root/chibio`;
the Chi.Bio software does not change them. Measure before and after (for
example `/sys/block/mmcblk1/stat`, field 7: sectors written).

### 8.2 Services

The control stack and the web service are the systemd units
`chibio-control.service` and `chibio-web.service` (installed in
`/etc/systemd/system/`). The control unit stops the legacy service
`chibio-legacy.service` when it starts, and the other way round. Stopping the
control unit stops its children in order (reactors write a final checkpoint,
then the HAL switches everything off); allow up to two minutes. Logs are in
journald (`journalctl -u chibio-control`, `-u chibio-web`). Software is
updated only between experiments.

## 9. Troubleshooting

| Symptom | Cause and remedy |
|---|---|
| Page does not load | The web service is down or the address is wrong: `systemctl status chibio-web`; port 5000. |
| "Supervisor unreachable" | The control stack is down or restarting: `systemctl status chibio-control`; wait a minute. Running experiments resume by themselves. |
| "HAL down" / "HAL unhealthy" | See the HAL card on the System page (bus state, watchdog). A HAL that does not come back needs `systemctl restart chibio-control`. |
| "No reactors found" | Plug a reactor in and press **Rescan slots** (System page, up to 35 s). Check the slot table: "unidentified" means the board's ID cannot be read. |
| Reactor `faulted` | Fix the cause (moisture, connector), then **Reset fault**. |
| Reactor `absent` / `paused` | It is unplugged or lost power. Reconnect; it resumes by itself. |
| "Not in the experiment" | The reactor has not been added: Setup tab. |
| Cannot add a reactor / validation error | Read the red messages on the Setup tab: a script that does not load, missing dependency (for example Light needs the cycle) or two scripts driving the same output. |
| Cycle will not switch on: "OD not calibrated" | Calibrate first (section 2.6). |
| Calibration stays at "waiting temperature" | The thermostat is off, or the temperature has not settled. Switch the thermostat on. Cancel with **Cancel the calibration**. |
| A controller shows "the last run failed" | Read the message in the banner (and the alerts). The controller keeps running and tries again at its next event; fix the cause, or switch it off. |
| Manual control greyed out | The output belongs to a controller: switch it off on the Controllers tab. Or the live connection is down. |
| "Clock unconfirmed" | Confirm the time (section 6). |
| Cannot create an experiment | Another experiment is current (end it), or the clock is unconfirmed (use "Confirm time and create"). |
| A setting is not in the web interface | Use `chibioctl reactor DEV set NAME VALUE` (for example `od_calibration.stir_level`). |
| Heater not heating, "heater locked" | Section 7: clear it on the System page after finding the cause. |
| A chart stays empty | No samples recorded in the range yet; or a history request failed and is not retried: reload the page. |

Known limitations (the full list is in [openissues.md](openissues.md)):

* The Overview shows OD 0.000 and growth rate 0.000 before the first cycle
  value, and while zigzag is off.
* `chibioctl --json reactor DEV vars --prefix` ignores the prefix, and
  `chibioctl reactors` shows a reactor as joined for a few seconds after the
  experiment ended.
* The external temperature sensor of some reactors reads about 40 C, and the
  IR sensor of some is noisy (about 1 C jumps); the thermostat is built to
  cope with the noise, but the external temperature feeds its feed-forward
  term while pumping.
* The web interface cannot set `pumpN.period` or `led_v.scale`.
* After a new experiment starts while the status of a reactor could not be
  read at that moment, the charts of that reactor may show the old
  experiment's last values for a short while.
