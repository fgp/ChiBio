# Chi.Bio OS — Refactoring Plan

**Status: DRAFT v0.15.** All decisions in §10 are settled. WP 0.1 and the
Phase 1 contracts (WP 1.1, 1.2) are drafted on branch `rust-wp-1-contracts`
and await review, which gates the parallel work of Phase 2.

> **Later redesigns supersede parts of this plan** (the specifications in
> docs/STATE.md, RPC.md, SCRIPTING.md and SAFETY.md are current; this plan
> is the design record): the run lifecycle `configure`/`start`/`stop` became
> `join` / `activate_script` / `deactivate_script` (docs/UI-BACKEND.md B1);
> checkpoint directories and record packets became one SQLite database per
> experiment (docs/SQLITE-STORAGE-PLAN.md); the `od.zero` variable and the
> `calibrate_od` / `measure_od` calls became the `std/od_calibration` script;
> run configurations have no `initial_values`; the `checkpoint_fallback` and
> `data_fallback` events do not exist. Sections below that describe those
> are kept as the record of the original design.

This plan builds on [ARCHITECTURE.md](ARCHITECTURE.md), which describes the
current system and is cited below by its section numbers (e.g. "ARCH §6.1").
The plan is meant to become detailed enough that each work package in §9 can be
handed to a separate agent or developer. Each work package states what it
depends on, what it delivers and when it is done.

### Changes since v0.14
* **WP 0.1 and Phase 1 contracts drafted** (`rust-wp-1-contracts`). The
  compiled contracts are in `crates/chibio-api` and `crates/chibio-clock`;
  the specifications in docs/RPC.md, docs/STATE.md, docs/SAFETY.md,
  docs/SCRIPTING.md and docs/DEVELOPMENT.md. Deviations from this plan:
  * **Crate layout** (§5.7): `chibio-types` and `chibio-hal-api` are merged
    into one `chibio-api` crate, which also holds the service traits and DTOs.
  * **One backend abstraction** (§5.2.8): `chibio-hal-core` is generic over
    `chibio_api::backend::{Backend, SlotBackend}`, a small set of raw
    per-slot operations. The real HAL and the simulator implement only that;
    leases, TTLs, interlock, envelope, spin-up, illumination restore, faults,
    routing and watchdog gating exist once.
  * **The HAL does the stirrer spin-up** (non-blocking, on its own timer), not
    the `stir.level` adapter (§5.4.2). Changing a running stirrer's level no
    longer re-runs the spin-up.
  * **Raw variable names** are two-level, `<namespace>.<name>`: `led_a.level`
    … `led_i.level`, `led_v.level`/`led_v.scale`, `pumpN.rate`/`pumpN.period`,
    `od.zero`/`od.cal_a`/`od.cal_b` (§5.4.2; docs/SCRIPTING.md §4).
  * **`option(...)`** is defined: a user parameter, always writable through
    the API, read-only for the script.
  * **The test safety profile also caps the heater TTL at 30 s**, and is the
    default of `SafetyConfig`.
  * **No fake spectrometer values:** a failed shot (after one retry with a
    chip reset) is an error, not the legacy "unity" reading.
  * **Branches** are named `rust-wp-<n>-<topic>`.
  * **The adapter trait** of WP 1.1 is left to WP 2.4: adapters are internal
    to `chibio-control`; their behaviour is specified in docs/SCRIPTING.md
    §4.2.

### Changes since v0.13
* **Planned testing of reactor crashes** (e.g. from moisture) and the
  supervised unplug tests (WP 6.1), plus research into a fork that tried to
  survive failing reactors (§9).
* **Fault model: a reactor that jams the bus** (§5.2.4). An unpowered reactor
  or a faulty cable can hold the I2C lines low. The HAL detects this after a
  channel select, resets the multiplexer, and quarantines that slot with
  backoff, so the other reactors keep working. Observed on the device: with
  the watchdog not toggled, all reactors are unpowered and the bus jams.

### Changes since v0.12
* **Hardware protection in the HAL** (§5.2.3a, D22):
  * **A thermal interlock:** a setpoint range of 0–50 °C as in the legacy
    code, a hard heater cut-off 2 °C above the cap (52 °C), and switch-off on
    stale or implausible temperature readings. During the implementation, a
    mandatory **test profile** lowers these to a 35 °C cap and a 36 °C
    cut-off.
  * **An actuator envelope** taken from the legacy software: value ranges, the
    stirrer spin-up sequence, fixed PWM frequencies and the laser scaling.

  Both are enforced below every script and process, because the hardware is
  not fool-proof.

### Changes since v0.10 (v0.11–v0.12)
* **All remaining decisions accepted as recommended** (§10): D1, D4, D5, D6,
  D8, D11, D13 and D15.
* **A user-confirmed time sets the system clock** (D14, §5.5). It replaces the
  application-level offset.
* **RPC uses `tarpc`** over Unix sockets with its JSON codec (D3, §5.1). Client
  and server are generated from service traits, and there are per-call
  deadlines. A hand-rolled JSON-over-Unix-socket RPC is the documented
  fallback if tarpc doesn't build for armv7/musl.

### Changes since v0.8 (v0.9–v0.10)
* **Persistent script values live in a `state` namespace** (`state.integral +=
  e`), not in top-level globals. Helper functions can access them, and
  top-level `let` is not allowed (§5.4.3, §5.4.5; verified in §5.4.10).
  Fields are declared by assigning their defaults at the top level. Writing an
  undeclared field is an error, and each field keeps its default's type.
* **Scripts access device variables directly** (`heater.duty = u`,
  `if temp.ir > thermostat.target`), with no `get`/`set` and no string names.
  This was verified in a local experiment, including in helper functions
  (§5.4.3, §5.4.10, D16).
* **The UI keeps working through a best-effort legacy adapter** (§5.6). It
  maps the old UI's routes onto the new API, with no aim for perfect
  fidelity. A proper UI redesign is a separate follow-up project, built on the
  `/api/v1` JSON API that this refactor delivers.
  *Superseded on the `rust-newui` branch (2026-12-09): the legacy page, the
  adapter and `/api/v1` are removed; the new UI and `/api/v2` are planned in
  [UI-REDESIGN.md](UI-REDESIGN.md) and [UI-BACKEND.md](UI-BACKEND.md).*

### Changes since v0.7
* **Reactors are identified by their device ID** (the IR thermometer serial),
  not by the slot they are plugged into (§3.8):
  * the HAL routes by device ID;
  * reactor processes and experiment folders are keyed by the raw device ID;
  * a reactor can move to another slot and resume there;
  * experiments may give reactors readable names, which are used in the UI
    and CSV exports;
  * the slot is kept only as part of the recorded data, in every record.

### Changes since v0.6
* **Experiments are device-wide** (§5.4.7, §5.4.8):
  * an experiment has a user-chosen name and a creation timestamp;
  * there is at most one current experiment;
  * each reactor takes part as a *reactor run* with its own start and stop.
* **On-disk layout.** Everything for an experiment lives under
  `experiments/<created>_<name>/<device-id>/`: the script snapshots, the
  checkpoints (`state/`) and the data packets (`data/`).
  `state/current_experiment.json` points to the current experiment.
* **Scripts are snapshotted once per reactor run.** Checkpoints record their
  hashes instead of copying them.

### Changes since v0.5
* **At most one checkpoint per minute** (§5.4.8).
* **Output data is written as JSON packet files**, not CSV (§5.4.11):
  * records with timestamps, which may be tentative;
  * small packets (default limit 64 KB);
  * the newest packet is rewritten on append, and its previous version is
    kept;
  * older packets keep only their final version;
  * events go into the same record stream.

  CSV becomes an export. Clock corrections are
  appended as records and applied by readers. Timestamps are never rewritten
  (§5.5).

### Changes since v0.4
* **Persistent state is written as versioned checkpoint directories**
  (§5.4.8):
  * each directory is written to `.tmp`, synced, and committed with a
    `MANIFEST.json` that lists SHA-256 checksums, then renamed into place;
  * the latest checkpoint and the one before it are kept;
  * if the latest is corrupt, the previous one is used, and the fallback is
    logged.

### Changes since v0.3
* **No waiting for the clock (D2, decided).** After a restart, operations resume
  at once, assuming zero time has passed since the checkpoint.
  * Scripts get `ev.dt_reliable = false` on the first run after such a resume.
  * Only data output deals with an unconfirmed clock. CSV rows go to a
    provisional file and are appended to the real CSV with corrected
    timestamps once the time is confirmed. JSON records are marked
    `t_tentative`.
  * The `AwaitingTime` state is gone (§5.5).
* **The watchdog uses the legacy timing** (D9): a 50 ms high pulse every
  ~200 ms, and a 2 s wait for the watchdog circuit at start-up (§5.2.6).
* **No hotfixes to the legacy code** (D10).
* **The standard experiment is one `cycle.rhai`** (D17).

### Changes since v0.2
* **Control loops are Rhai scripts** (§3.6, §5.4). A reactor is a device
  object holding typed variables. Scripts attach to it, own resources (raw
  variables), and export their own variables, e.g. `thermostat.target` and
  `cycle.od_target`. This replaces the `ControlLoop`/`CycleModule` traits
  of v0.2.
* **Event model.** Scripts declare events, which for now are timers only
  (`every`, `after`). Handlers run to completion, may call `sleep()`, and
  receive `dt` and `missed`. Script globals are kept and persisted whenever a
  handler run completes.
* **One thread per script.** The UI reads and writes the device variable store
  directly, never through a script thread.
* **Script sources are snapshotted into the experiment state** at start. Later
  edits are ignored.
* Rhai behaviour was checked with a local experiment (§5.4.10). New work
  packages: WP 0.3 (Rhai on armv7), WP 2.4 (variable store and adapters),
  WP 3.1–3.3 (runtime, coordinator, standard scripts).

### Changes since v0.1
* **Language:** the plan now assumes **Rust for all on-device components**.
  Python stays only for offline tooling: the legacy harness that records golden
  traces from the old code (§2, §3.6).
* **Ownership is per resource, not per reactor.** Each control loop holds
  leases on just the actuators it drives. The thermostat is its own loop,
  independent of the slower turbidostat cycle. It lives above the HAL, so it
  can be tested against the simulator (§3.3, §5.2.3, §5.4).
* **The API is decoupled from the control loops.** A reactor process still
  hosts all of a reactor's control loops. Web requests are served by separate
  threads that read published snapshots, and they never wait on a control loop
  (§3.4, §5.4.6).
* **Clock handling.** If the clock is not trusted after boot, experiments are
  held until a user confirms the time in the web UI. The browser's time is the
  default (§5.5).

---

## 1. Goals and non-goals

### Goals
| # | Goal | Main mechanism in this plan |
|---|---|---|
| G1 | Separate the web UI from experiment control | Separate services. The web UI holds no hardware state and no experiment state. It talks to the supervisor and the reactors over RPC; the one exception (decided 2026-12-09, docs/UI-BACKEND.md B4) is that `chibio-web` may open experiment databases **read-only**, for long-range history, with the shared read crate `chibio-store-read` and under the reader rules of docs/STATE.md §14. It never writes them. |
| G2 | Make the system robust to failures | Each reactor and each control loop is its own fault domain. Leases and time-to-live limits are enforced by the HAL. Experiment state is persisted and resumed. |
| G3 | Fix the fragile locking | One process owns the I2C bus. Inside it, each reactor has its own serial executor, and the bus lock is scoped. |
| G4 | Make the control loop easier to extend | Control loops are user-editable **Rhai scripts** attached to a reactor. They own resources, export variables and react to (timer) events. Rust keeps the HAL, the runtime and safety. |
| G5 | Make the system testable | The hardware sits behind traits. There is a simulator, a fake I2C bus, and deterministic simulated time. Characterisation tests run against the legacy code. |

### Non-goals (for now)
* **Security and authentication.** The device is not exposed to the internet.
* **A UI redesign.** That is a separate follow-up project. Here the existing
  UI keeps working through a **best-effort** adapter (§5.6), plus the few
  additions the new behaviour needs.
* **Changing the control algorithms.** They are ported so that they behave the
  same, which characterisation tests check. Fixing bugs and races is in scope.
* **Upgrading the operating system.**

---

## 2. Constraints

### 2.1 The target device
These were measured on the device (`ssh chibio`) on 2026-12-08.

| Fact | Value | Consequence |
|---|---|---|
| OS | Debian 10.5, kernel 4.19.94-ti, **glibc 2.28** | Cross-compile either a static musl binary or against glibc 2.28 (§2.2). |
| CPU | 1 × ARMv7 core (AM335x) | Prefer blocking threads over busy polling. CPU load is low. |
| RAM | 483 MB total, ~390 MB available, **no swap** | Rust processes use ~1–3 MB RSS each. Memory is not a constraint for the layout below. |
| I2C | `/dev/i2c-2`, char device 89:2 | The `i2cdev` / `linux-embedded-hal` crates work: plain `I2C_SLAVE` ioctl, SMBus word reads. |
| GPIO | P8_11 (watchdog) = `gpio45`, P8_15 (multiplexer reset) = `gpio47`, P8_17 (D-latch) = `gpio27`, already exported as sysfs outputs. `/dev/gpiochip0..3` also exist. | Use the `gpio-cdev` (preferred) or `sysfs_gpio` crate. No pinmux handling is needed. |
| Clock | **There is no usable RTC at boot.** The journal for the current boot starts at 2019-02-14, before NTP synced. `systemd-timesyncd` is active. | Wall time is untrusted until NTP syncs or a user confirms it. Operations don't wait for that; only timestamps in the data output are provisional until then (§5.5). |
| Hardware watchdog | The legacy code drives P8_11 high for 50 ms, low for 150 ms (a ~200 ms period), and waits 2 s after starting it before initialising the devices. Its comment says "at least once per second". The real trip time is unknown. | Reuse exactly the legacy parameters (D9). Restarting the HAL process may trip it, and every reactor then powers down. Recovery must handle that (§5.2.5). |
| Python | 3.7.3 | Only relevant for running the legacy service. The new stack doesn't use Python on the device. |

### 2.2 Dev machine and toolchain
* The dev machine runs Ubuntu 24.04 LTS, with rustup and Rust 1.85 already
  installed.
* **Cross-compiling** uses `cargo-zigbuild` with `zig` as the linker. The
  default target is `armv7-unknown-linux-musleabihf`, which gives fully
  static binaries with no glibc dependence. The fallback is
  `armv7-unknown-linux-gnueabihf.2.28` (D6).
* Compiling *on* the device is not realistic.
* **Deploying** means copying the binaries to `/root/chibio/bin/` on the device.
  That directory is gitignored. A small `deploy` script does the copy, using
  rsync or scp.
* **Python on the dev machine** is only for the legacy harness (WP 0.2). Any
  Python 3 works, in a venv with `flask numpy simplejson`, so that the legacy
  `app.py` can be imported with fake hardware modules.

### 2.3 Device permissions
These are recorded in project memory. Writes are only allowed inside
`/root/chibio` and `/tmp`, plus `chibio-*` systemd units in
`/etc/systemd/system/`, plus changing the system clock for tests (it must be
restored afterwards). Every other change, including other systemd units,
`/run` and the rest of `/etc`, needs explicit permission for that change.
The `deploy-and-run-on-device` skill (`.claude/skills/`) holds the authoritative list.

**Any I2C access from new code requires stopping the legacy `chibio.service`
first.** Two processes switching the multiplexer at the same time would corrupt
each other's transfers.

---

## 3. Assessment of the proposed architecture

### 3.1 Separate the web UI and device control into two services → **Agree**
This fixes ARCH §6.4:
* hardware initialisation no longer happens at import time;
* the gunicorn timeout can no longer kill experiments;
* the web service is stateless and can be restarted freely.

### 3.2 A single process owns the hardware → **Agree, with refinements**
All eight reactors share one multiplexed bus. If one process (the **HAL**) owns
it, access is serialised with no locking between processes, and the HAL is the
natural owner of the hardware watchdog.

The refinements:
* **Coarse-grained operations.** The HAL offers domain operations, not register
  access: "measure the spectrum with the laser at 0.5", "set the heater to 0.3
  with a TTL of 90 s", "run pump 1 forward for 1.2 s". Each operation is atomic
  for its reactor, which fixes ARCH §6.2.
* **Two levels of serialisation.**
  * A per-reactor executor queue makes operations atomic for that reactor.
  * A bus lock is scoped to a single multiplexer-select-and-transfer burst and
    is never held across a sleep. This fixes ARCH §6.1.

  While one reactor's spectrometer integrates, the bus is free for the others.
* **The HAL is the safety layer, not a control layer.** It holds no control
  loops (§3.3). It enforces leases and TTLs and isolates faults per reactor.

### 3.3 HAL objects with proxies; ownership per resource → **Agree, and ownership is per resource**
Every component except the HAL sees the hardware through Rust traits
(`Controller`, `Reactor`). There are three implementations:
* the real one, inside the HAL process;
* an RPC client, used by the other processes;
* the simulator, used by tests and the sim deployment.

**Leases are taken per resource**, not per reactor:
* Resources are the actuators: `HEAT`, `STIR`, `UV`, `PUMP1..4`, `LEDA..I`,
  `LASER650`.
* A control loop leases exactly the resources it drives. For example:
  * the thermostat holds `{HEAT}`;
  * the turbidostat cycle holds `{STIR, PUMP1, PUMP2}`;
  * light actuation holds `{LEDD}`.
* If a lease expires because its holder hung or crashed, the HAL sets **only
  those resources** to their safe value. The other loops on the same reactor
  are unaffected.
* Sensors need no lease. Reads are atomic HAL operations.
* Spectrometer measurements with illumination are atomic too:
  * the requested light is switched on, the reading taken, and the previous
    levels restored, all in one HAL operation;
  * with `exclusive_optics` set, all other optical outputs are dark for the
    duration of the measurement.

  So no loop can contaminate another loop's measurement.

**Why the thermostat is not in the HAL:**
* It would then be untestable without hardware.
* It would mix control policy into the single point of failure.

As a script above the HAL (§5.4), it is tested against the simulator like
every other loop. The HAL only guarantees that the heater is off within its
TTL if the thermostat stops.

### 3.4 Per-reactor processes, and the web/control-loop blocking concern
**One process per present reactor** (`chibio-reactor`). It hosts:
* the reactor's **device variable store**;
* the Rust adapters;
* one **thread per attached script**, for example `thermostat` (every 30 s)
  and `cycle` (every 60 s);
* the built-in `manual` owner.

Scripts exchange data through the store. For example, the thermostat's MPC term
reads `pump1.rate`. Separate processes isolate reactors from each other.

**The web never waits on a script:**
* **Reads** (status, history) are snapshots of the variable store, taken under
  a short lock.
* **Writes** to exported variables, such as `thermostat.target`, are
  validated against the variable's metadata and stored at once. A script sees
  the new value at its next `get`.
* **Manual hardware commands** run on the API thread, directly against the HAL.
  * Measurements are always allowed. They are atomic HAL operations.
  * Output changes are allowed only for resources that no script owns.

  A slow HAL operation then delays only that HTTP request, not a script.
* **Long manual jobs**, such as device characterisation, run as a temporary
  script.

Fault isolation inside a reactor process (§5.4.6):
* **Script errors** are values returned by Rhai. A script that fails
  repeatedly or misses its deadlines becomes `Failed`. Its ownership is
  released, so the HAL safes its outputs. The other scripts keep running.
* **A wedged thread**, which needs a bug in Rust code, makes the supervisor
  restart the reactor process. All scripts resume from their last completed
  handler runs. **Other reactors are never affected.**

### 3.5 Persist state every iteration and resume → **Agree; this makes global faults survivable**
These survive as pauses rather than lost experiments:
* HAL crashes, watchdog trips, power cuts and reboots;
* any loop or reactor-process crash.

They survive because state is persisted atomically after every step and
re-applied on resume. The details are in §5.4.5 and §5.4.8:
* a device-ID check before resuming;
* handling the gap in time;
* provisional timestamps while the clock is unconfirmed (§5.5).

### 3.6 Language: Rust for the system, Rhai for control loops (D13)
* **Hardware access is easy** (§2.1). Cross-compiling is routine (§2.2).
* **Rust** is used for the HAL, the RPC, the supervisor, the web service and the
  reactor runtime and adapters. It brings no GC pauses near the watchdog,
  tiny processes and strong typing where safety lives.
* **Rhai** (an embedded, sandboxed scripting language written in Rust) is used
  for **all control loops**: the standard thermostat, cycle, turbidostat,
  chemostat, zigzag, light and fluorescence loops, and user programs (G4).
  * Scripts can't reach files or the network.
  * They can't crash the host.
  * They have operation, size and call-depth limits.
  * They can be edited without rebuilding.
* **Python remains offline only.** The legacy harness (WP 0.2) records golden
  I2C traces and characterisation vectors as JSON fixtures. The Rust driver
  tests and the script harness replay them.
* **RPC uses `tarpc`**, with service traits generating the clients and servers (§5.1).

### 3.7 Additions beyond the proposal
1. **A supervisor**, which starts and restarts the HAL and the reactor
   processes and owns the clock trust state.
2. **Deterministic simulated time.** Every blocking call a script can make
   (`sleep`, measurements, hardware writes) is provided by the runtime. On
   virtual time, the clock advances only when every script thread is blocked
   in such a call. A 48 h experiment takes seconds and is reproducible
   (§5.4.4).
3. **Golden traces and characterisation vectors** from the legacy code (WP 0.2).
4. **The `chibioctl` CLI**, for poking at the HAL and the reactors and for
   `script test` runs on the simulator.

### 3.8 Reactor identity: device ID, not slot (decided)
A **reactor is identified by its `device_id`**: the unique ID of its IR
thermometer, read from four MLX90614 registers, as the legacy `GetID()` does.
For example, the reactor currently on M0 reports `49163623021729157794`.

The **slot** (`M0`…`M7`, the multiplexer channel) is only where the reactor is
plugged in right now. Concretely:
* **The HAL** finds the `device_id` in each slot when it scans, and **routes
  every operation by `device_id`** to whatever slot that device is in now. No
  layer above the HAL addresses slots. `ReactorInfo` reports the current slot,
  for information and recording.
* **Reactor processes** are spawned per present device
  (`chibio-reactor --device <id>`).
* **Experiment folders** use the **raw device ID**:
  `experiments/<exp>/<device-id>/`. Readable names are never used in paths,
  so renaming can't break anything.
* **Readable names** are optional, set per experiment in `experiment.json`
  (`reactor_names: {device_id: "R3"}`). They can be changed at any time. The
  UI and the CSV exports use them; nothing else depends on them.
* **The current slot is not stored in any state file.** Every data record
  carries the `slot` it was produced on (§5.4.11), so the connection history
  is part of the data.
* **Moving a reactor** to another slot, even during a run, is not an error.
  After the next scan the HAL routes to the new slot, re-initialises the chips
  there, and bumps `boot_epoch`. The reactor process re-applies its outputs
  and carries on. The data shows the new `slot` from then on.
* **Error cases:**
  * **The same `device_id` in two slots.** That is physically implausible and
    means a bad ID read. The HAL marks both `Faulted (duplicate id)` until a
    rescan resolves it.
  * **A slot whose ID can't be read.** The internal thermometer answers but the
    IR thermometer doesn't. The HAL reports it as `Unidentified` in `scan` and
    `health`. It is usable only for diagnostics, not in experiments.
  * **A replaced IR thermometer** is out of scope (decided). It doesn't happen
    during experiments, and a reactor with a new thermometer is simply a new
    device.

---

## 4. Target architecture overview

```
 Browser (legacy UI via adapter)                     chibioctl (CLI, tests)
     │ HTTP                                              │
     ▼                                                   │ RPC: tarpc over Unix sockets
 ┌──────── chibio-web (axum) ────────┐                   │
 │ stateless; legacy adapter+/api/v1 │                   │
 └───────────────┬───────────────────┘                   │
                 │ RPC                                   │
 ┌───────────────▼───────────────────────────────────────▼───────────────────────┐
 │ chibio-supervisor  (spawns/monitors children; ControlService; clock trust)     │
 │   ├── chibio-hal ── owns /dev/i2c-2 + GPIO                                     │
 │   │     RPC threads → per-reactor executor threads → Bus (scoped lock)         │
 │   │     safety thread (leases/TTL) · watchdog thread                           │
 │   ├── chibio-reactor M0 ─┬ device variable store (typed vars, owners, meta)  │
 │   │                      ├ Rust adapters: heater TTL, stir ramp, pump PWM,   │
 │   │                      │   LEDV mix, temp sampler, calibration, measure_*  │
 │   │                      ├ script thread: thermostat.rhai  (owns heater)     │
 │   │                      ├ script thread: cycle.rhai  (owns stir,pump1,pump2)│
 │   │                      ├ manual owner · persistence writer · recorder      │
 │   │                      └ API threads (ReactorControl) ── never block scripts│
 │   └── chibio-reactor M1 … (one per present reactor)                            │
 └────────────────────────────────────────────────────────────────────────────────┘
   /root/chibio/state/current_experiment.json → /root/chibio/experiments/<created>_<name>/<device-id>/{scripts,state,data}/
```

| Caller | Callee | Interface |
|---|---|---|
| web, chibioctl | supervisor | `ControlService`: list reactors (with socket paths), rescan, health, time status, confirm time, create, query and end the experiment |
| web, chibioctl | reactor Mx | `ReactorControl`: status, history, config, lifecycle, manual commands |
| reactor process (device D) | hal | `Reactor` trait for device D, routed by the HAL to its current slot (lease-checked) |
| supervisor | hal | `Controller` trait: scan, health |

---

## 5. Component designs

### 5.1 RPC (`crates/chibio-rpc`)
**Choice: [`tarpc`](https://crates.io/crates/tarpc) over Unix domain sockets**
(D3, decided):
* **Generated code.** Each service is a Rust trait annotated with
  `#[tarpc::service]`. tarpc generates the typed client and the server
  plumbing. Messages are ordinary serde types, so nothing is encoded or framed
  by hand.
* **Transport and codec.** tarpc's `serde_transport` over Unix sockets, with
  the **JSON codec**, so captured traffic stays readable. bincode remains an
  option if it is ever needed.
* **Deadlines.** Every call carries a tarpc `context` deadline, with a default
  per method that the caller can override. That is exactly the "every call has
  a timeout" requirement.
* **Runtime.** tarpc runs on tokio. Each process that serves or calls RPCs
  runs a small tokio runtime for that. The HAL executors and the script
  threads stay blocking threads, and RPC handlers hand work to them over
  channels (or `spawn_blocking`) and await the result.
* **`chibio-rpc` adds what tarpc doesn't provide:**
  * a socket-path convention, and a helper to bind and serve;
  * a client wrapper that **reconnects lazily** and maps transport failures to
    `Unavailable` and expired deadlines to `Timeout`;
  * **no automatic retries**, because operations are not idempotent in
    general;
  * mapping domain errors into the `Result` types of the service traits;
  * blocking facades over the async clients, for callers that run on plain
    threads (the reactor runtime and `chibioctl`).
* **Pinning.** tarpc is pre-1.0 and has had breaking changes, so its version
  is pinned in the workspace.
* **Interoperability.** The services are callable only from Rust. Debugging
  and scripting go through `chibioctl`.

**Fallback (if tarpc proves unsuitable).** If tarpc does **not build for
`armv7-unknown-linux-musleabihf`**, or turns out to be unworkable on the
device, implement a small hand-rolled RPC instead. WP 0.1 checks the build and
WP 2.1 measures a call. The hand-rolled design is:
* frames of a 4-byte big-endian length followed by UTF-8 JSON;
* a request and a response enum per service, serialised with serde (requests
  `#[serde(tag = "method", content = "params")]`);
* the envelope `{"v": 1, "id": n, "timeout_ms": t, "req": {...}}`, with
  responses `{"ok": …}` or `{"err": {"kind": …, "message": …}}`;
* one thread per connection on the server side;
* a client struct that implements the same trait, with lazy reconnect and
  per-call timeouts.

The service traits are the contract either way, so only `chibio-rpc` changes.

**Events.** There are none in v1. Clients poll.

**Socket directory**
* Configurable.
* For development: `/tmp/chibio/`.
* For production: `/run/chibio`, through systemd `RuntimeDirectory=`, which
  needs permission (D7).

### 5.2 HAL (`crates/chibio-hal`, binary `chibio-hal`)

#### 5.2.1 Trait sketch (superseded by `chibio_api::hal` and `chibio_api::backend`, WP 1.1)
```rust
pub enum Output   { Led(Led), Uv, Laser650, Stir, Heat }          // physical only; Led = A..I
pub enum Resource { Output(Output), Pump(PumpId) }               // PumpId = 1..=4
pub enum ReactorState { Absent, Ready, Faulted { reason: String } }
pub struct DeviceId(String);                     // raw IR-thermometer ID, e.g. "49163623021729157794"

pub struct ReactorInfo {
    pub device_id: DeviceId, pub slot: Option<Slot>,   // current slot (informational; may change)
    pub state: ReactorState,
    pub led_version: Option<u8>, pub outputs: Vec<Output>,
    pub leases: Vec<LeaseInfo>,          // holder, resources, expiry
    pub boot_epoch: u64,                 // bumps whenever the HAL (re)initialises this reactor's chips
}
pub struct SpectrumRequest {
    pub bands: Vec<Band>, pub gain: u8, pub steps: u8,
    pub illumination: Vec<(Output, f64)>,   // applied only for the duration of the measurement
    pub exclusive_optics: bool,             // all other optical outputs dark during measurement
}

pub trait Controller: Send + Sync {
    fn devices(&self) -> Vec<ReactorInfo>;                    // all known devices, present or not
    fn reactor(&self, id: &DeviceId) -> Arc<dyn Reactor>;     // routed to the device's current slot
    fn scan(&self) -> Result<ScanResult>;                     // per slot: device_id | Empty | Unidentified | Duplicate
    fn health(&self) -> Result<HalHealth>;          // bus status, mux resets, watchdog, uptime
}

pub trait Reactor: Send + Sync {
    fn info(&self) -> Result<ReactorInfo>;
    // --- leases (per resource) ---
    fn acquire(&self, holder: &str, res: &[Resource], dur: Duration) -> Result<LeaseId>;
    fn renew(&self, lease: LeaseId) -> Result<ReactorInfo>;
    fn release(&self, lease: LeaseId) -> Result<()>;         // leased resources → safe values
    // --- actuators (lease-checked) ---
    fn set_outputs(&self, lease: LeaseId, levels: &[(Output, f64)], ttl: Option<Duration>) -> Result<()>;
    fn run_pump(&self, lease: LeaseId, pump: PumpId, dir: Direction, dur: Duration) -> Result<()>;
    fn stop_pumps(&self, lease: LeaseId) -> Result<()>;
    // --- sensors (no lease) ---
    fn read_temperatures(&self) -> Result<Temperatures>;
    fn measure_spectrum(&self, req: &SpectrumRequest) -> Result<Spectrum>;
}
```
**Errors** are one enum: `Absent`, `Faulted`, `LeaseConflict`, `LeaseExpired`,
`NotLeased`, `InvalidArgument`, `Bus`, `Unavailable`, `Timeout`.

**Admin operations** are on a separate `HalAdmin` trait for the supervisor:
force-release leases, all-off for a device, and reset a fault.

**What stays inside the HAL:**
* PWM frequencies and PCA9685 initialisation;
* spinning the stirrer up at full speed first;
* the laser DAC scaling (`sf=0.303`) as a hard limit;
* the AS7341 SMUX, banks and timing;
* thermometer decoding, with correct two's complement;
* detecting the LED board version;
* the >100 °C IR glitch filter.

**Everything else is above the HAL:**
* the virtual white LED `LEDV` and how it mixes LEDB and LEDI;
* OD calibration and averaging;
* every controller.

#### 5.2.2 Concurrency
* **Routing.** The HAL keeps a `device_id → slot` table, updated by each scan.
  An operation for a device goes to the executor of the device's current slot.
  For a device that is not present, it fails with `Absent`.
* **RPC threads** submit operations to that slot's **executor** (a thread with a
  channel queue) and wait on a reply channel with the call's timeout.
* **One executor per slot** runs operations in order, so operations are atomic
  for the reactor.
* **`Bus`** provides `bus.with_slot(slot, |dev| { … })`.
  * It holds a `Mutex` guard for the duration of the closure: select the
    multiplexer channel, verify, transfer, deselect.
  * Sleeps inside it are forbidden. `FakeBus` panics if one happens.
* **The safety thread** wakes every 250 ms.
  * It enforces lease expiry and output TTLs.
  * It submits the resulting safe-off operations to the executors. It never
    touches the bus directly.
* **The watchdog thread** follows §5.2.6.
* **No lock is held across an executor boundary**, so deadlock is impossible by
  construction.

#### 5.2.3 Leases and TTL (safety)
* A lease covers a set of resources for one holder. Holder names look like
  `M0/thermostat`.
  * A lease conflict is an error.
  * The default lease duration is 30 s. Clients renew at duration/3.
  * When a lease expires or is released, its resources go to their safe
    values: off, or 0.
* **Mandatory TTLs:**
  * `HEAT` and `UV` need a `ttl`, capped at 120 s. Renewing means re-setting
    the output.
  * Pumps only exist as `run_pump(dur)`, capped at 300 s.
* **Optional TTLs:** LEDs, `STIR` and `LASER650` (illumination outside
  measurements is unusual).
* **Worst case when a loop dies:**
  * the heater is on for at most its TTL (≤ 120 s);
  * pumps run for at most their remaining duration;
  * everything else goes off at lease expiry (≤ 30 s).

  In ARCH §6.5 these stayed on indefinitely.

#### 5.2.3a Hardware protection (decided, D22)
The hardware is **not fool-proof**. Overheating can burn out the heating
element, and over-driving actuators can destroy them. So the HAL, below every
script, reactor process and lease, enforces a protective envelope. The shared
logic lives in `chibio-hal-core`, so the simulator enforces exactly the same
rules.

**Thermal interlock (per reactor):**
* **Setpoint range: 0–50 °C**, taken from the legacy thermostat range
  (`'Thermostat': {'min': 0.0, 'max': 50.0}`). It is configured as
  `safety.min_setpoint_c` / `safety.max_setpoint_c`, and scripts can never
  change it.
  * The HAL has no notion of setpoints, so the cap is enforced by the variable
    store. Any exported variable that declares `role: "temperature_setpoint"`,
    such as `thermostat.target`, has its maximum clamped to the cap,
    whatever the script declares.
  * Writes above the cap are rejected, both from scripts and from the API or
    UI.
* **Hard cut-off: IR temperature > cap + 2 °C**, i.e. 52 °C by default
  (config `safety.heater_cutoff_c`).
  While `HEAT > 0`, the HAL safety thread has the reactor's executor read the
  IR temperature every 2 s, independently of any script. It switches the
  heater off and **locks** it in any of these cases:
  * the IR temperature exceeds the cut-off;
  * there has been no successful IR read for 6 s;
  * a reading is implausible: outside 0–80 °C, or a jump of more than 5 °C
    between consecutive reads.
* **While the heater is locked,** `set_outputs(HEAT > 0)` fails with
  `HeaterLocked {reason}`. The lock clears automatically:
  * after an over-temperature trip, once the IR temperature is below the
    cut-off minus 2 °C, with fresh readings;
  * after a sensor fault, after 3 consecutive good reads.

  Every trip is recorded as an event. **Three trips within 30 minutes latch the
  lock** until it is reset explicitly through `HalAdmin`, which is a user
  action.
* **Heater duty cap:** config `safety.max_heater_duty`, default 1.0 as in the
  legacy code. It can be lowered.
* **The test profile** (`safety.profile = "test"`) is **mandatory for all
  testing during the implementation.** The device runs unsupervised then.
  * It sets the cap to **35 °C** and the cut-off to **36 °C**.
  * The HAL logs the active profile at start-up and reports it in `health()`.
  * Every heating test must check that the profile is active, and refuse to
    run otherwise.
  * Only the production configuration installed at cutover (WP 6.2) uses the
    0–50 °C range. Exercising targets above 35 °C on real hardware needs the
    user present and their explicit go-ahead.
* The heater TTL (§5.2.3) still applies on top of this.

**Actuator envelope** (taken from the legacy software, which is the only range
known to be safe for this hardware):

| Output | Enforced by the HAL |
|---|---|
| All PWM outputs (LEDs, UV, stirrer, heater, pumps) | duty ∈ [0, 1]. Out-of-range values are rejected with `InvalidArgument`, not clamped silently. |
| PWM frequencies | Fixed to the legacy values: reactor PCA9685 prescale `0x03` (≈1526 Hz), pump-board prescale `0x1e` (≈200 Hz). They are not configurable through any API. |
| Stirrer | Starting it always uses the legacy spin-up: 1.0 for 1.5 s, then 0.5 for 0.75 s if the target > 0.4, then 0.7 for 0.75 s if the target > 0.8, then the target. The legacy default level is 0.5. Config `safety.max_stir` defaults to 1.0, the legacy maximum. |
| Laser (DAC) | The legacy scaling `sf = 0.303` is applied inside the driver and cannot be bypassed. |
| Pumps | Only `run_pump(duration)`, with duration ≤ 300 s; duty ∈ [-1, 1] as in the legacy code. |
| UV | TTL required (§5.2.3); level ∈ [0, 1]. |

* **Changing any envelope value** means changing HAL code or the safety config,
  with a review. Scripts can never change them.
* **Tests (WP 2.2):** every interlock condition and envelope rule is tested on
  `FakeBus` and on the simulator: over-temperature, stale reads, implausible
  readings, the lock and unlock rules, latching, the spin-up sequence, and
  rejecting out-of-range values.

#### 5.2.4 Fault model (replaces every `os._exit`)
| Failure | Response | Scope |
|---|---|---|
| A transient I2C error | Retry the burst up to 3 times with backoff of 10, 20 and 40 ms. | operation |
| Retries exhausted, or a PWM read-back mismatch after retries | The operation fails with `Bus`. The reactor's failure counter increments. | operation |
| N consecutive failed operations on a reactor (default 5), or the internal thermometer stops responding | The reactor becomes `Faulted`. The HAL makes one best-effort all-off attempt and drops its leases. Every later operation fails with `Faulted`, until a scan finds it healthy again, which re-initialises the chips and bumps `boot_epoch`. | **one reactor** |
| The multiplexer won't switch or verify | Retry; then reset the multiplexer through P8_15. Bus health degrades. | bus |
| **One reactor jams the bus.** For example, a reactor that has lost power, or a faulty or half-plugged cable, holds SDA or SCL low as soon as its channel is selected. Every later transfer times out (`ETIMEDOUT`, then `EBUSY`; "timeout waiting for bus ready"). | Detect it right after a channel select: a transfer that times out while that slot is selected, when the bus was healthy before the select. Then: (1) reset the multiplexer through P8_15, which deselects all channels and frees the upstream bus; (2) confirm the bus works by selecting nothing or another known-good slot; (3) **quarantine** that slot: mark it `Faulted (bus jam)` and never select it again until a rescan with backoff (30 s, then 1 min, then 5 min…) probes it successfully. A probe is a single select plus one thermometer read, followed immediately by a multiplexer reset if it fails. The other reactors keep running. | **one reactor** |
| **A jammed reactor's heater (or UV) may still be on** — its PWM chip keeps driving it, unmonitored. | Immediately one emergency-off burst on that slot (`SlotBackend::emergency_off`, the only exception to "never select a quarantined slot"), then a mux reset. If that fails: when the heater's TTL has run out, a **controlled power cycle** of all reactors (watchdog off for `safety.powercycle_off_s` = 3 s, boot wait, forced re-init, `boot_epoch` + 1). Rate-limited: that slot is not re-probed for 10 min; after 2 power cycles within 30 min only manual re-admission. Trade-off: a brief global pause instead of an uncontrolled heater (docs/SAFETY.md §6.5). | global (deliberate, rare) |
| The bus jams when no slot is selected, or keeps jamming after the multiplexer reset and quarantine. Examples: every reactor is unpowered because the watchdog tripped, or the bus fault is upstream of the multiplexer. | Treat it as a `BusFault` (next row). It is legitimately global. Once power or the bus comes back, recovery runs through `boot_epoch` re-initialisation (§5.2.5). | global |
| The bus is unrecoverable for longer than T (10 s), or an executor is stuck (§5.2.6) | `BusFault`. Stop kicking the watchdog, which powers down every reactor. Keep trying to recover, and kick again once healthy. | **global (deliberate)** |
| A request for an absent or faulted device | Return an error. The process never exits. | call |
| The same `device_id` in two slots, or an unreadable ID | `Faulted (duplicate id)` or `Unidentified` (§3.8). | those slots |

#### 5.2.5 Recovery after a watchdog trip or a HAL restart
The rule: **a reactor's chips are (re)initialised every time the reactor goes
from not-Ready to Ready, or shows up in a different slot.** That covers HAL
start, `scan`, recovery from `Faulted`, moving to another slot, and a detected
power loss: PCA9685 MODE1 or the prescaler reading back their
defaults is checked on `renew`.

Every such transition bumps `boot_epoch`. Reactor processes watch it and
re-apply all their desired outputs. That makes recovery automatic and
idempotent, and fixes the PWM-frequency-after-power-loss bug noted in
`setPWM`.

#### 5.2.6 Watchdog policy
* **The timing is the same as the legacy code (D9).** The watchdog thread
  drives P8_11 high, waits 50 ms, drives it low, and waits 150 ms. At
  start-up it begins toggling, then waits 2 s ("to allow the watchdog circuit
  to boot") before touching the reactors. All of these are config constants,
  with the legacy values as defaults.
* It toggles **only while the HAL is healthy**. Healthy means:
  * every executor has made progress, or is idle, within 5 s; and
  * there is no sustained `BusFault`.
* A per-reactor `Faulted` state **never** affects the watchdog.

#### 5.2.7 Drivers (`chibio-hal/src/drivers/`)
| Driver | Chip |
|---|---|
| `mux` | the multiplexer at 0x74 |
| `pca9685` | the PWM chips at 0x60 (reactor) and 0x61 (pump board) |
| `as7341` | the spectrometer at 0x39 |
| `mcp9808` | the thermometers at 0x18 and 0x1b |
| `mlx90614` | the IR thermometer at 0x5a: SMBus temperature and ID words |
| `dac` | the laser DAC at 0x48 |
| `gpio` | gpio45, gpio47, gpio27 |

* All drivers are written against an `I2cDevice` trait, so they run on either
  `LinuxI2c` or `FakeBus`.
* The register sequences must match the legacy golden traces from WP 0.2,
  except for documented, intended differences.

#### 5.2.8 Simulator (`crates/chibio-sim`)
* `SimController` and `SimReactor` implement the same traits.
* The physics runs on a `Clock`:
  * logistic growth;
  * dilution from pump run-times;
  * OD → transmission;
  * a first-order thermal model with heater input;
  * fluorescence.
* Fault injection:
  * an absent device;
  * moving a device to another slot;
  * a duplicate or unreadable ID;
  * fail the next N operations;
  * hang an operation;
  * power-cycle (bumps `boot_epoch`).
* It also enforces leases and TTLs exactly like the real HAL. That shared logic
  lives in a `chibio-hal-core` crate that both use.
* The simulator can run in-process (tests) or be served by the `chibio-hal`
  binary with `--backend sim` (full-stack tests and demos).

### 5.3 Supervisor (`crates/chibio-supervisor`)
* It is the main process of `chibio-control.service`. It does no hardware work.
* **Start-up:**
  1. Determine the clock trust state (§5.5).
  2. Spawn `chibio-hal` and wait until it is ready.
  3. Run `scan`.
  4. Spawn one `chibio-reactor --device <id>` per present device (§3.8).
* **Monitoring:** it watches its children by exit status and a periodic
  `ping`.
  * A dead reactor process is respawned with backoff. Before that, the
    supervisor force-releases that device's leases through `HalAdmin`.
  * If the HAL dies, it is respawned. Reactor processes keep their state, see
    `Unavailable`, and recover when the HAL returns (§5.2.5).
* **Rescanning:** every 60 s and when asked. A newly seen device gets a
  process. A process whose device has become Absent stays alive in
  `WaitingForReactor`. A device that moved slots keeps its process, because
  the HAL re-routes it.
* **It serves `ControlService`:**
  * `list_reactors()`: device ID, current slot, readable name (from the current experiment) and socket path;
  * `rescan()`;
  * `health()`;
  * `restart_reactor(device_id)`;
  * `time_status()`;
  * `confirm_time(epoch_ms)`;
  * `set_reactor_name(device_id, name)`, which writes it into the current experiment;
  * `create_experiment(name)`, `current_experiment()` and `end_experiment()`
    (§5.4.7). The supervisor writes `state/current_experiment.json` and the
    experiment-level `experiment.json`, and tells the reactor processes.
* **On SIGTERM:** reactor processes persist their state and exit, then the HAL
  switches every reactor off and exits (D4).

### 5.4 Reactor process (`crates/chibio-control`, binary `chibio-reactor`)

A reactor is a **device object**: a typed store of variables. Rust adapters
provide raw variables backed by the HAL. **Rhai scripts** attach to the reactor.
Each script owns some variables and exports new ones. Every control loop,
including the standard thermostat and turbidostat, is a script. Rust provides
the runtime, the adapters and safety.

#### 5.4.1 The device variable store
* **One store per reactor**, shared by the scripts, the API threads and the
  recorder.
  * A variable has a name, a type (float, int, bool, string), a unit, a range,
    a default, and flags: `writable` (from the UI), `record` (to the data
    records) and
    `persist`.
  * It also has an **owner**: a script, `manual`, or none for read-only
    sensor values.
* **Namespaces:**
  * `heater.duty`, `pump1.rate`, `temp.ir` and so on are raw variables from
    the adapters;
  * `<script>.<name>` are exported by scripts, e.g. `thermostat.target` and
    `cycle.od_target`.
* **Access:**
  * Anyone may read any variable. Reads are snapshots taken under a short lock.
  * Only the owner may write an owned raw variable.
  * The UI may write exported variables flagged `writable`, after the store
    checks type and range.
  * **API threads read and write the store directly. They never go through a
    script thread** (§5.4.9).
* **Ownership:**
  * A script declares `own(["heater", "pump1", ...])`. Owning a raw resource
    means owning all of its variables.
  * Ownership is exclusive. Conflicts are rejected when the experiment starts.
  * Ownership maps onto the HAL leases (§5.2.3). The runtime holds a lease per
    script for the resources that script owns.
  * In future a script may also own another script's exported variable, e.g. a
    ramp script owning `thermostat.target`. Ownership cycles are rejected.

#### 5.4.2 Raw-variable adapters (Rust)
The adapters turn hardware operations into "desired value" variables. While
the owner is healthy (§5.4.6), the runtime keeps the hardware matching the
desired values. After a `boot_epoch` change it re-applies them all.

| Variables | Adapter behaviour |
|---|---|
| `heater.duty` ∈ [0,1] | `set_outputs(HEAT)` with a TTL, renewed while the owner is healthy |
| `stir.level` ∈ [0,1] | direct; the HAL applies the spin-up ramp (1.0 → 0.5 → 0.7 → target) when it goes from 0 to > 0 (docs/SAFETY.md §4) |
| `pump{1..4}.rate` ∈ [-1,1] | slow PWM: once per `pump.period` (default 63 s), `run_pump(dir, |rate|·period)` |
| `led_{a..i}.level`, `uv.level` | direct; UV has a TTL |
| `led_v.level` (virtual white) | mixes into LEDB and LEDI (legacy `ScaleFactor`, `led_v.scale`). Owning `led_v` requires owning `led_b` and `led_i`. |
| `temp.{internal,external,ir}` (read-only) | a sampler refreshes them every 10 s, and on demand |
| `od.zero`, `od.calib.{a,b}` | calibration constants for each device (persisted). Written by the CalibrateOD action. |

Measurements are **functions**, not variables, because they are atomic HAL
operations with `exclusive_optics`:
* `measure_spectrum(bands, gain, steps, illumination)`;
* `measure_od(n)`: the average of n laser readings, calibrated with `od.*`;
* `measure_fp(led, bands, gain)`.

#### 5.4.3 Script structure
The syntax below is illustrative; the final API is settled in WP 1.2,
`docs/SCRIPTING.md`.

```rhai
// thermostat.rhai — standard library script
export("target", #{ unit: "°C", min: 0.0, max: 50.0, default: 37.0, writable: true, record: true });
own(["heater"]);
on(every(30.0), "control");

state.integral = 0.0;                         // defaults for persisted values (overridden on restore)
state.last_target = -1.0;
const GAIN_P = 0.25;                          // constants are fine at top level

fn control(ev) {                              // ev: #{ now, dt, dt_reliable, missed, first }
    let e = thermostat.target - temp.ir;      // device variables: read directly
    // PI + MPC, ported from legacy Thermostat(); MPC term reads pump1.rate
    ...
    heater.duty = u;                          // write directly (owned; checked against metadata)
    state.last_target = thermostat.target;    // persisted; also usable from helpers
}
```
```rhai
// cycle.rhai — standard measurement/turbidostat cycle (simplified)
own(["stir", "pump1", "pump2"]);
export("od_target", #{ min: 0.0, max: 10.0, default: 0.5, writable: true, record: true });
export("od", #{ record: true });
on(every(60.0), "cycle");
state.cycles = 0; state.integral = 0.0; state.integral2 = 0.0;

fn cycle(ev) {
    stir.level = 0.0;
    sleep(5.0);                               // settle; only this script's thread waits
    cycle.od = measure_od(4);
    // RegulateOD port: compute p1 from cycle.od, cycle.od_target, ev.dt, integrators
    pump1.rate = p1;
    pump2.rate = p1 * 4.0 + 0.07;
    sleep(pump2_ontime(pump2.rate));          // helper function: device variables work there too
    stir.level = cycle.stir_level;
    state.cycles += 1;
}
```
* **The top level is declarative only.** It may call `export`, `own`,
  `option`, `on`, define `const`s, and assign **defaults** to `state.*`. The
  hardware and measurement functions are not registered while a script loads,
  so calling one at the top level is an error. The top level runs again on
  every restart.
* **Persistent values live in the `state` namespace** (decided):
  * **Private.** `state` refers to the running script's own state map.
    Scripts share data only through exported variables.
  * **Accessible everywhere.** `state.x` works in handlers **and** in helper
    functions. It is resolved like a device namespace (see below), so the Rhai
    rule that helpers can't see globals does not matter for it.
  * **Full mutation support (verified):** `state.count += 1`,
    `state.list.push(x)` and `state.m.x = 3` all write back.
  * **Declared through their defaults** (decided). Assigning `state.x = …`
    while the script loads *declares* `x`, and the value is its default.
    * **After loading, only declared fields exist.** Writing an undeclared field
      is an error, e.g. *"state.integal is not declared (declared: integral,
      history)"*, so a typo can't silently create a new field. Reading an
      undeclared field is also an error.
    * **Each field keeps the type of its default.** Integers and floats may
      convert into each other. Arrays and maps aren't checked inside, only
      against the size limits. Assigning a different type is an error at the
      assignment.
  * **Plain data only:** numbers, bools, strings, and arrays and maps of those.
    The setter rejects anything else, such as function pointers.
  * **Visible for debugging.** The committed state can be read through the API,
    but not written.
* **No top-level `let`.** The loader rejects non-`const` top-level variables,
  because they would silently not persist. Ordinary `let` locals inside
  functions are fine.
* **Device variables are accessed directly** as `<namespace>.<name>`, for
  example `heater.duty`, `temp.ir`, `pump1.rate`, `thermostat.target` and
  `cycle.od`. There is no `get`/`set` and no string names (D16). This works in
  handlers **and** in helper functions. Implementation (verified, §5.4.10):
  * **A variable resolver** (`Engine::on_var`) turns each namespace name
    (`heater`, `temp`, `thermostat`, …) into a lightweight handle object. The
    set of namespaces is taken from the store: raw resources plus exported
    script namespaces. The resolver is engine-level, so it also works in
    helper functions, which can't see globals.
  * **Property access falls back to an indexer** registered on the handle
    type. So `heater.duty` reads the store, and `heater.duty = u` writes it.
    No per-variable registration is needed.
  * **Writes are checked** in the indexer setter: ownership, type and range
    against the metadata. A violation becomes an ordinary script error, e.g.
    *"'thermostat.target' is not owned by this script"*, or *"'heater.duty' = 3
    out of range [0,1]"*. Reading an unknown name fails with *"unknown variable
    'temp.irr'"*.
  * **Writability.** The resolver hands out the handle as a *shared* value.
    Rhai marks every resolver result read-only, but for shared values it
    checks the inner value, which stays writable. This relies on documented
    Rhai semantics, but it is subtle, so the Rhai version is pinned and a
    regression test covers it.
  * **Shadowing.** The resolver ignores a name when a local or global variable
    of that name is in scope. A script's own `let temp = …` therefore wins
    (verified). Top-level `let` is rejected anyway (§5.4.3), so a clash can only
    come from a function-local variable named like a namespace. Inside that
    function, the local then wins.
  * **Numbers.** The indexer setters accept both `i64` and `f64`, so
    `heater.duty = 1` works.
* **Other runtime functions** stay native functions: `measure_*`, `sleep`,
  `after`, `log`, `now` and `record`. Native functions are visible everywhere,
  including helpers.

#### 5.4.4 Events and execution model
* **Event declarations** use the generic form `on(<event>, "<handler>")`.
  * v1 implements time events only:
    * `every(period_s)`, which repeats;
    * `after(delay_s)`, a one-shot that may also be called from inside a
      handler, e.g. to chain steps.
  * Later events slot into the same form: variable changes, threshold
    crossings, experiment start/stop.
* **The event argument** is `ev = #{ now, dt, dt_reliable, missed, first }`:
  * `dt` is the time in seconds since this handler's last run; it includes any
    downtime;
  * `missed` is the number of runs skipped since then;
  * `dt_reliable` is false only when the interval spans a resume made while
    the clock was unconfirmed. `dt` then assumes a zero gap (§5.5);
  * `first` is true on the first run of an experiment.
* **Missed runs execute once, not once per missed tick.** That applies after
  downtime and when a handler overruns its period. The next tick is aligned to
  the period, and `missed` reports what was skipped. Scripts use `dt` and
  `missed` to handle gaps; for example, growth estimation skips a large `dt`.
* **Threads:**
  * Each script has **one thread** that runs its handlers in order. Handlers
    of one script never run at the same time, so its `state` needs no locking.
    Different scripts, such as the thermostat and the cycle, run in parallel.
  * `sleep(s)` blocks only that script's thread. Events for that script that
    fall due meanwhile are queued, with the "missed" rule applied.
* **Every blocking call is provided by the runtime:** `sleep`, the measurement
  functions, and the hardware applied by `set`. That gives the runtime
  control at each one:
  * it can stop a script (§5.4.6);
  * it can track liveness;
  * it can run on **virtual time** in tests. The virtual clock advances only
    when every script thread is blocked in a runtime call, so simulations are
    deterministic.

#### 5.4.5 Persistence of script state and experiment state
* **Changes to `state` are committed when a handler run completes.** This works
  like a transaction.
  * During a run, `state` writes go to a working copy.
  * When the run completes, the working copy becomes the committed state. The
    checkpoint writer picks it up, together with the variables flagged
    `persist` (§5.4.8).
  * If a run fails or is stopped, the working copy is reset to the committed
    state.
  * If a handler is interrupted mid-run (by a crash, stop or restart), its
    `state` changes since the last completed run are lost. The handler runs
    again from the top at its next event.
  * A Rhai handler cannot be resumed from the middle of a `sleep()`. The
    hardware side of the interruption is covered: on resume, the desired
    values are re-applied first.
* **Restoring:**
  1. Run the top level, which declares the `state` fields and writes their
     defaults.
  2. Overwrite them with the saved state. Script sources are snapshotted per
     experiment, so the saved and declared fields normally match. If they
     don't, saved fields that are no longer declared are dropped with a
     warning event, and newly declared fields keep their defaults.
  3. Schedule the events. The first run of each handler sees the gap in
     `ev.dt` and `ev.missed`.

  The experiment in §5.4.10 confirmed this round-trip through JSON.
* **Script sources are part of the experiment state.** When a reactor first
  starts in an experiment, the sources of all its attached scripts are copied
  into `experiments/<exp>/<device-id>/scripts/`. Edits to library scripts after
  that are ignored until the next experiment (decided).

#### 5.4.6 Safety, limits and liveness
* **Engine limits for each script:**
  * a maximum number of operations between runtime calls;
  * a call-depth limit;
  * limits on string, array and map sizes.

  A runaway `loop {}` is stopped with an error (verified).
* **Deadlines:**
  * the compute time between two runtime calls must stay under 1 s, checked
    through Rhai's progress callback, which also checks the stop flag;
  * a whole handler run has a maximum duration, by default the handler's
    period, so sleeping time counts;
  * HAL calls have RPC timeouts.
* **Stopping:** the stop flag makes the next runtime call (`sleep`, `set`,
  `measure_*`) or the progress callback return a termination error. The
  handler unwinds, its uncommitted `state` changes are discarded (§5.4.5),
  and the thread exits.
* **Liveness rule:**
  * The runtime keeps a script's owned outputs at their desired values (TTL
    renewal, pump PWM) **only while the script is healthy**. Healthy means its
    handlers run when due and finish within their deadlines.
  * A script that is unhealthy, or fails K times in a row (default 3), becomes
    `Failed`. Its ownership is released, the HAL safes those outputs, and the
    error is shown in the UI and recorded as an event record (§5.4.11).
  * Other scripts are unaffected. The thermostat keeps going when the cycle
    script fails.
* **Containment:**
  * A script error never crashes the process: Rhai returns errors, and panics
    in native functions are caught.
  * A wedged script thread, which needs a bug in Rust code, makes the
    supervisor restart the reactor process. All scripts then resume from their
    last completed runs.

#### 5.4.7 Experiments, reactor runs and lifecycle
**An experiment is device-wide.**
* It has a **user-chosen name** and a **creation timestamp**, which is trusted
  time (§5.5).
* It contains the data of **every reactor** that takes part. Independent
  experiments running in parallel on one device are not supported.
* There is **at most one current experiment** at a time.
* The supervisor owns it, through these `ControlService` calls:
  * `create_experiment(name)`;
  * `current_experiment()`;
  * `end_experiment()`.

**A reactor run** is one reactor's part in the current experiment:
* its attached scripts, with source snapshots taken at its first start;
* the initial values of their exported variables;
* its data stream, checkpoints, and start and stop events.

Reactors join and leave independently:
* M0 can start when the experiment is created, M2 can join an hour later, and
  M0 can stop early.
* A stopped reactor can be started again within the same experiment. It
  continues the same data stream and reuses its script snapshots; later
  library edits are ignored (§5.4.5).
* A reactor that is not part of the current experiment, or any reactor when
  there is no experiment, only allows manual control. It writes no
  checkpoints or data.

**Ending an experiment:**
1. Stop every running reactor.
2. Write the final checkpoints and flush the data (D20).
3. Mark the experiment `ended` in its `experiment.json`.
4. Clear `state/current_experiment.json`.

Only then can a new experiment be created.

**The standard reactor run** is `cycle.rhai` + `thermostat.rhai`, plus
optional `light.rhai` and `custom/*.rhai`. Together they reproduce the legacy
control behaviour.

**Lifecycle** (per reactor):
```
WaitingForReactor ─(device Ready)─► Idle ─start─► Running ─stop─► Stopping ─► Idle
       ▲                           ▲               │  ▲
       └── device Absent ◄─────────┴── Faulted ◄───┘  └── resume (from persisted Running; never waits for the clock)
```
* **Start** requires a current experiment:
  1. On the first start in this experiment, snapshot the scripts.
  2. Validate the scripts: load them and check the ownership conflicts.
  3. Take ownership. `manual` gives up resources that a script needs.
  4. Write the checkpoint and a `start` record.
  5. Run the `first` events.
* **Stop:** the stop flag is set, the threads exit, ownership is released, and
  the outputs go safe. A checkpoint and a `stop` record are written. There are
  no generation counters, so ARCH §6.3 cannot happen.
* **When the HAL reports the device `Faulted`:** the scripts pause with their
  state kept. When the device is Ready again, possibly in another slot, the
  run resumes (D5).

#### 5.4.8 State on disk and resume
**Layout:**
```
/root/chibio/
  state/
    current_experiment.json             # pointer: folder name of the current experiment (absent = none)
  experiments/
    2026-12-08T15-30-00_glucose-pulse/  # <creation time>_<sanitised name>; sorts chronologically
      experiment.json                   # name as typed, created (trusted wall time), participating device_ids,
                                        #   optional reactor_names {device_id: name}, ended
      49163623021729157794/             # raw device ID (§3.8)
        reactor.json                    # attached scripts (names + SHA-256), first start time
        scripts/*.rhai                  # source snapshots, written once at the first start
        state/
          ckpt-000123/                  # previous valid checkpoint (kept)
          ckpt-000124/                  # latest checkpoint
            run.json                    # lifecycle, accumulated elapsed time, last_commit_wall,
                                        #   provisional-segment info (§5.5), last flushed data seq
            script_state/<script>.json  # committed `state` map of each script
            vars.json                   # persist-flagged variables: calibration, desired outputs, exported values
            history.json                # downsampled (≤ 200 points) UI history
            MANIFEST.json               # written last: seq, schema_version, script hashes, file list with size + SHA-256
          ckpt-000125.tmp/              # a checkpoint being written (ignored on load, deleted at start-up)
        data/                           # JSON packet stream (§5.4.11)
      50211184023317560213/
        …
```
* **Folder names.** The name of an experiment folder is its creation time
  followed by the user's name for it. The name is reduced to `[A-Za-z0-9._-]`;
  the exact text is kept in `experiment.json`. If the name already exists, a
  suffix is added.
* **`state/current_experiment.json`** is written atomically: write to a
  temporary file, `fsync`, rename, `fsync` the directory. If it is missing or
  unreadable, the supervisor scans `experiments/` for the newest experiment
  that is not `ended` and logs that it fell back.
* **The experiment's own files.** `experiment.json`, `reactor.json` and
  `scripts/` change rarely: at creation, when a reactor joins, and at the end.
  They are written atomically in the same way.
* **Each checkpoint** records the script hashes. When it is loaded, the hashes
  are checked against `scripts/`.

**Writing a checkpoint** (single writer thread):
1. Create `ckpt-<seq+1>.tmp/` and write every file into it. `fsync` each file.
2. Write `MANIFEST.json` last, then `fsync` it and the directory.
3. Rename `ckpt-<seq+1>.tmp` to `ckpt-<seq+1>`, and `fsync` the `state/`
   directory.
4. Delete every checkpoint older than the two newest **valid** ones. A
   checkpoint is valid if it passed validation when it was loaded, or if this
   process wrote it.

**When checkpoints are written:**
* **At most one checkpoint per minute** (decided; changed to one per
  15 min on 2026-12-09 with the SQLite storage, docs/STATE.md §5.3).
  * A completed handler run in any script, or a config or lifecycle change,
    marks the state dirty.
  * The writer writes a checkpoint when the state is dirty and at least 60 s
    have passed since the last one.
* **A crash loses at most about 1 minute of controller state.** Scripts then
  resume from slightly older `state`. Data is handled separately (§5.4.11).
* **Exception (D20, decided):** a checkpoint is written immediately, regardless
  of the limit, on experiment start, experiment stop and clean shutdown
  (SIGTERM). These are rare and deliberate, so planned restarts lose nothing.
  The pending data records are flushed at the same moments (§5.4.11).
* Each checkpoint is a full snapshot of the reactor: the latest committed
  `state` of *every* script, plus the variables. The state is a few tens of kB,
  so the wear on the eMMC is negligible.

**Loading** (at start-up of the reactor process):
1. Delete leftover `*.tmp` directories.
2. Try the checkpoints from newest to oldest. Validation means:
   * `MANIFEST.json` parses;
   * the schema version is supported;
   * every listed file exists with the right size and SHA-256;
   * every JSON file parses and deserialises;
   * the script hashes match `scripts/`.
3. Use the first valid one.
   * **If the latest is corrupt:** rename it to `ckpt-<seq>.corrupt` for
     diagnosis, use the previous one, and write a `checkpoint_fallback` event
     record.
   * Falling back costs about 1 more minute of controller state. Data records
     are not affected, because they live in their own packet files
     (§5.4.11).
4. **If no checkpoint is valid**, do not resume. Go to Idle with a visible
   error, and leave the directories untouched for inspection.

Directories marked `.corrupt` are kept and never count towards the two kept
versions. A size cap removes the oldest ones beyond 5.

**Resume:**
1. The supervisor reads `state/current_experiment.json` and passes the
   experiment folder to each reactor process. A reactor whose run was
   `Running` resumes. The others start Idle.
2. Each process handles exactly one device, so there is nothing to check for
   a mismatched reactor. A process waits in `WaitingForReactor` until its
   device is Ready, in whatever slot.
3. If the clock is `Unconfirmed`, assume a zero gap and open a provisional
   segment (§5.5). Otherwise compute the real gap, which scripts see through
   `ev.dt` and `ev.missed`.
4. Re-apply the desired outputs.
5. Restore the scripts (§5.4.5) and continue.

Elapsed experiment time is the accumulated time plus the monotonic time since
the resume.

#### 5.4.9 API, UI and manual control (`ReactorControl`)
* **API threads** serve `status()` (a variable snapshot with metadata and
  owners), `history()` and `events()`.
* **Writes** go through `set_variable(name, value)`, which validates against
  the metadata and returns at once. Scripts see the new value at their next
  `get`. Lifecycle commands go to the coordinator.

  **No API call waits on a script thread.**
* **Manual output control** uses the built-in `manual` owner. It takes free
  raw resources on demand, and the runtime keeps them applied. A write to a
  resource owned by a script is rejected with `ResourceBusy {owner}`, which the
  UI shows as "controlled by thermostat".
* **Manual measurements** run on the API thread directly against the HAL.
  They are atomic and use `exclusive_optics`.
* **The variable metadata** (unit, range, writable, owner) is exposed through
  the API, so the future UI can be generated largely from it.

#### 5.4.10 Rhai facts verified (2026-12-08, rhai 1.x, local experiment)
| Fact | Result |
|---|---|
| Globals across repeated handler calls from Rust, with a persistent `Scope` and the top level not re-run | They work: values persist, e.g. 1 → 2 → 3 |
| Globals in a helper function called from a handler | **"Variable not found"**. Helpers can't see globals. |
| A `Scope` saved as JSON and restored after the top level runs again | It works. The handler continues from the restored values. |
| A runaway loop with `set_max_operations` | Aborted with "Too many operations" |
| `global::CONST` in functions | It works, but only for constants |
| A `state` namespace (resolver + shared handle + `Dynamic` indexer) | `state.count += 1`, `state.list.push(x)`, `state.m.x = 3` and mutations from a helper function all write back. An undefined field is a clean error. |
| Device variables through `on_var` plus a string indexer on a handle type: reads in handlers and helpers | They work, e.g. `thermostat.target - temp.ir` inside a helper |
| Writing `heater.duty = u` when `on_var` returns a plain value | **Fails** with "Cannot assign to indexer of constant", because resolver results are forced read-only |
| The same write when `on_var` returns a **shared** value | It works. The setter's ownership and range checks surface as script errors. |
| A local `let temp = 5` while `temp` is a namespace | The local wins when the resolver checks `ctx.scope().contains(name)`, both at top level and inside functions |

Verified in WP 3.1 (2026-12-09, rhai 1.27 `sync` + `internals`; pinned by
tests in `chibio-control/src/runtime/tests/regressions.rs`):

| Fact | Result |
|---|---|
| `export(...)` / `#{ default: … }` as in docs/SCRIPTING.md | **Parse errors** in plain Rhai: `export` is a module keyword, `default` (and `go`, `match`, `new`, …) are reserved. Fixed with a token mapper (`Engine::on_parse_token`, needs the `internals` feature) that turns them into identifiers. Reserved words still cannot be **function** names. |
| Rhai's core package `sleep(f64)` | It is a real `thread::sleep` and wins over a native `sleep(Dynamic)` (exact-type match first). The runtime registers `sleep(f64)` and `sleep(i64)`. |
| `global::CONST` in a function called with `call_fn(eval_ast = false)` | "Variable not found" (global constants are collected only while top-level statements run). The runtime re-declares `const X = X;` before each handler call and also registers the constants as a global module, so they are visible directly in helpers too. |
| Thread per script with `sync` | Works: one `Engine` + `AST` + `Scope` per script thread. |
| Abort from the progress callback | Works: `ErrorTerminated`, not catchable by `try`/`catch`; checked per operation (stop flag) with our own per-stretch operation count. |
| Panics in native functions | Caught with `catch_unwind` around `call_fn` (release profile `panic = "unwind"`); the run fails with a script error. |
| Measured on the device (BeagleBone, armv7, release) | Load + validate 4 thermostat-sized scripts: **~19 ms**. One handler call (resolver reads, helper, `state` commit, device write): **~0.72 ms**. Full scheduled run on a `VirtualClock` (thread hand-offs, timers, monitor, clock driver): **~1.6 ms**. RSS of the test binary: 1.6 MB → **4.4 MB** with store, adapters and 4 running scripts (4.7 MB after 2000 runs). Test binary size 4.8 MB (static, includes the whole crate and tests). All 46 runtime tests pass on the device. |

#### 5.4.11 Recording: JSON data packets
Output data is written as a stream of **records** into **JSON packet files**,
one stream per experiment. CSV is no longer written live. It is produced on
demand by an exporter (D12).

**Records.** Every record has a timestamp. The stream also carries the events
that used to go to the events log, so there is one stream:
```json
{ "seq": 18342, "kind": "sample", "source": "cycle", "slot": "M0",
  "t_wall": 1765180800123, "t_exp": 86400.12, "t_tentative": false, "segment": 3,
  "values": { "cycle.od": 0.512, "cycle.od_target": 0.5, "pump1.rate": 0.013, "temp.ir": 37.02 } }
{ "seq": 18343, "kind": "event", "source": "runtime", "slot": "M0", "t_wall": …, "t_exp": …, "t_tentative": false,
  "segment": 3, "event": "script_failed", "data": { "script": "light", "error": "…" } }
```
* **Fields:**
  * `seq` increases strictly within the experiment;
  * `t_wall` is epoch ms and `t_exp` is the elapsed experiment time in
    seconds;
  * `t_tentative` is true while the clock is unconfirmed (§5.5);
  * `segment` counts resumes. It identifies which time correction applies;
  * `slot` is the slot the reactor was plugged into when the record was
    produced. This is the only place the slot is kept (§3.8). Because of it,
    packets don't need a slot in their header.
* **Sample records** contain the variables flagged `record`. A script can also
  log its own records with `record(#{...})`.
* **Event records** cover resumes and gaps, checkpoint fallbacks, script
  failures and ownership changes. Clock confirmations are their own record
  kind (§5.5).

**Layout** (inside the reactor's folder in the experiment, §5.4.8):
```
experiments/<created>_<name>/<device-id>/data/
  packet-000041.json                  # older packets: final version only
  packet-000042.v000017.json          # newest packet: previous version
  packet-000042.v000018.json          # newest packet: latest version
```
Each packet version is **one JSON document**:
`{"experiment": "<folder name>", "device_id": "…", "packet": 42, "version": 18, "first_seq": …, "last_seq": …, "records": [ … ]}`.
Finalised older packets are renamed to `packet-<n>.json` without the version
number.

**Appending** (one writer thread per reactor):
* **Buffering.** New records are buffered in memory and flushed periodically.
  The default flush interval is 60 s. A flush also happens at a lifecycle
  change and on clean shutdown.
* **Flushing:**
  1. Estimate the size: the current packet's serialised size plus the new
     records' serialised size.
  2. **If it stays ≤ the packet limit (default 64 KB):** write the next version of the newest packet,
     containing all its previous records plus the new ones. Write it as
     `…v<k+1>.json.tmp`, `fsync`, rename, `fsync` the directory. Then delete
     `v<k-1>`, so that `v<k>` and `v<k+1>` remain.
  3. **If it would exceed the limit:** the newest packet's latest version becomes
     final. Write `packet-<n+1>.v000001.json` with the new records (tmp, `fsync`,
     rename, `fsync` the directory). Then rename the old packet's latest version
     to `packet-<n>.json`, delete its older version, and `fsync` the directory.
     The order guarantees that there is always a complete, synced copy of every
     record that has been flushed.
* **Wear estimate.** A sample record with about 20 variables is roughly
  0.5 KB, so a reactor produces about 1 KB a minute: about 1.5 MB a day of
  actual data.
  * Rewriting the newest packet costs on average half the packet limit per
    flush. With the **64 KB** default and one flush a minute, that is about
    32 KB × 1440 ≈ **46 MB a day per reactor**, or about 0.4 GB a day with 8
    reactors. That is negligible for eMMC.
  * A 64 KB packet holds about an hour of data, so there are about 24 files a
    day and roughly 700 per month per reactor. That is unproblematic.
  * Much smaller packets (< 8 KB) gain little. eMMC pages and erase blocks, and
    the metadata cost of `fsync`, dominate at that size.
  * The packet limit and the flush interval are config settings. WP 6.1
    measures the real write volume.

**Loading or recovery** (at start-up, or for reading):
* Finalised packets are parsed. A finalised packet that fails to parse should
  not happen, but it is reported and skipped, never deleted.
* For the newest packet, use the latest version that parses and has
  consistent `seq` values. If it falls back to `v<k>`, the records that were
  only in `v<k+1>` are lost: at most one flush interval. A `data_fallback`
  event records this.
* Leftover `.tmp` files are deleted.
* Records that were buffered and not yet flushed when a crash happened are
  lost: at most one flush interval.

**Consistency with checkpoints.** Each checkpoint records the last flushed data
`seq`. On resume, records after that `seq` (data flushed after the checkpoint
was written) are kept. Controller state may be up to 1 min older than the data,
so a `resume` event notes the checkpoint `seq` and the data `seq`. The UI
history (`history.json` in the checkpoint) is brought up to date from those
newer records.

**Exports:**
* `chibioctl export <experiment> --csv`, and a download in the web UI, write
  a CSV with one column per recorded variable, plus `slot`. Reactors are
  labelled with their readable names from `experiment.json` where set, and by
  device ID otherwise.
* There is **no compatibility with the legacy output formats** (decided). The
  legacy CSV columns and file names are not reproduced.
* The exporter applies the clock corrections (§5.5), and can flag or exclude
  unresolved segments.

### 5.5 Clock trust and provisional timestamps
**Principle:** operations **never wait** for the clock. After a restart,
everything resumes at once, as if **no time had passed** between the last
checkpoint and the resume. Only **data output** treats timestamps as
provisional until the clock is confirmed (decided, D2).

**The trust state** is owned by the supervisor. It is one of `Synced`,
`Unconfirmed` or `UserConfirmed`:
* `Synced` is read from `timedatectl show -p NTPSynchronized`, or
  `/run/systemd/timesync/synchronized`. Both are read-only.
* The clock is also `Unconfirmed` if the wall clock is earlier than the newest
  `last_commit_wall` in any persisted state, because then it is definitely
  wrong.

**Resuming while `Unconfirmed`:**
* **Experiment time.** Elapsed experiment time continues from the checkpoint:
  the accumulated time plus the monotonic time since the resume. The gap is
  assumed to be 0. This starts a **provisional segment**.
* **Scripts.**
  * The first run of each handler after the resume gets `ev.dt` computed with
    a zero gap, `ev.missed = 0`, and **`ev.dt_reliable = false`**. That is the
    only run whose interval spans the unknown gap.
  * Later runs in the segment have reliable `dt`, because they are measured on
    the monotonic clock.
  * `clock_confirmed()` (a native function) reports the global state, for
    scripts that care.
  * A future event type, `clock_confirmed(gap)`, could tell scripts the true
    gap afterwards. It is not in v1.

**When the clock becomes trusted** (NTP syncs, or a user confirms):
* The true wall time at the resume is `trusted_now − monotonic_since_resume`.
* The gap of the current segment is
  `G = true_wall_at_resume − last_commit_wall`.
* The accumulated elapsed time of the experiment is shifted by `G`. From then
  on, `exp_time` is correct.

**Data output while `Unconfirmed`** (§5.4.11). Timestamps are **never
rewritten**:
* **While unconfirmed,** records are written normally to the packet stream,
  with `"t_tentative": true` and the current `segment` number. `t_exp` and
  `t_wall` assume a zero gap.
* **On confirmation,** a record is appended:
  `{"kind": "clock_confirmed", "segment": s, "gap_s": G, "source": "ntp"|"user", …}`.
  Readers (the exporter, the UI, analysis tools) add `G` to the tentative
  timestamps of segment `s`. The in-memory UI history is corrected in place.
* **Several restarts before confirmation.** This is rare, e.g. a reboot loop
  with no network. Only the **last** segment's gap can be computed, because the
  earlier ones ended before a trusted time existed. The earlier segments get a
  `clock_unresolved {segment}` record. Their timestamps stay tentative, with
  the zero-gap assumption, and the exporter flags them or excludes them on
  request.

**Creating a new experiment while `Unconfirmed`.** A user is present at the UI
in this case. The create dialog, where the user types the experiment's name,
also asks them to confirm the time, with the browser's time as the default.
Experiments therefore always have a trusted creation time, which also names
the experiment folder.

**The web UI:**
* While `Unconfirmed`, it shows a non-blocking banner: "Device clock not
  confirmed since …; data timestamps are provisional".
* The banner has a **Confirm time** button. It pre-fills the browser's
  `Date.now()`, the user only has to confirm, and it calls
  `confirm_time(epoch_ms)`.

**Applying the confirmed time: the supervisor sets the system clock** (D14,
decided).
* **How.** It calls `clock_settime(CLOCK_REALTIME)`. The service runs as root,
  so it has `CAP_SYS_TIME`. It does **not** use `timedatectl set-time`, which
  refuses while automatic time synchronisation is enabled.
  `systemd-timesyncd` stays active and simply takes over once it gets a sync.
* **Effects:**
  * `CLOCK_MONOTONIC` is unaffected, so scheduling, `dt` and the elapsed
    experiment time don't jump.
  * Only wall timestamps (`t_wall`) and the clock-sanity check
    (wall < `last_commit_wall`) see the change.
  * The trust state becomes `UserConfirmed`.
  * The gap correction is computed and logged as in the steps above, with a
    `clock_confirmed {source: "user"}` record.
* **Bonus.** timesyncd records the last known time on disk (in
  `/var/lib/systemd/timesync/clock`) and restores at least that value at boot.
  So a confirmed time also makes the next boot's starting clock less wrong.
* **If NTP syncs before anyone confirms,** that confirms the time
  automatically (`source: "ntp"`).
* **If NTP syncs after a user confirmation,** timesyncd corrects the clock. The
  supervisor sees the change, logs the discrepancy as an event, and re-writes
  no data.
* **All components** still read wall time through the `Clock` trait. That keeps
  tests deterministic (`VirtualClock`), but it no longer applies an offset.
* **Testing on the device.** Agents may change the device's system clock to
  test this path, and must restore an NTP-synchronised clock afterwards
  (`CLAUDE.md`). It is part of WP 6.1, and the logic is otherwise tested with
  `VirtualClock`.

### 5.6 Web service (`crates/chibio-web`, axum)
The UI will be redesigned in a separate project after this refactor. Here the
web service is **stateless** and has two parts:
* **`/api/v1` (JSON) is the lasting interface.** It covers everything the
  future UI needs, as a thin layer over `ControlService` and `ReactorControl`:
  * reactors (device ID, slot, name, state);
  * variable snapshots with metadata and owners, and writing variables;
  * lifecycle: start and stop a reactor; create, end and query the
    experiment;
  * reactor names;
  * script status and errors;
  * history and data records;
  * manual measurements and manual output control;
  * time status and confirmation;
  * CSV export.
* **The legacy UI adapter is best-effort** (decided: kept, but not
  perfected). It serves the existing `templates/index.html`, where the only
  template expression is `url_for` for `HTMLScripts.js`, which becomes a
  static path. It also serves `static/`.
  * It reimplements the legacy routes (ARCH §4) against `/api/v1`, or
    directly against `ControlService` and `ReactorControl`.
  * `/getSysdata/` returns roughly the legacy JSON shape, built from the
    reactor's variables and history, so `HTMLScripts.js` keeps working.
  * The UI's M0–M7 buttons map to whichever device is currently in that
    slot. `UIDevice` is kept in the web process, as in the legacy code.
  * Controls are mapped onto the standard scripts' variables, e.g.
    `/SetOutputTarget/Thermostat/…` → `thermostat.target`, and manual output
    routes → the `manual` owner.
  * **Gaps are acceptable.** Legacy features that don't map cleanly may be
    approximated or left out, as long as they are listed in
    `docs/UI-ADAPTER.md`.
* **Small UI additions** for the new behaviour:
  * the clock-unconfirmed banner with Confirm time (§5.5);
  * a create-experiment dialog (name plus time confirmation), and end
    experiment;
  * fault and script-error banners;
  * "controlled by …" on rejected manual commands.

### 5.7 Workspace layout
```
Cargo.toml                    # workspace
crates/
  chibio-api/                 # (merges chibio-types + chibio-hal-api) all shared types, HAL traits,
                              #   Backend/SlotBackend, SafetyConfig, ReactorControl/ControlService, file formats
  chibio-rpc/                 # tarpc services, socket helpers, reconnecting clients, error mapping, blocking facades
  chibio-hal-core/            # generic over Backend: routing, executors, leases/TTL, interlock, envelope, faults
  chibio-hal/                 # bin: drivers, bus, gpio, watchdog, fault model, --backend {real,sim}
  chibio-sim/                 # physics + SimController/SimReactor + fault injection
  chibio-clock/               # Clock trait, SystemClock (+set_system_time via clock_settime), VirtualClock
  chibio-control/             # bin chibio-reactor: variable store, raw adapters, Rhai script runtime,
                              #   experiment coordinator, persistence, recorder, ReactorControl API
  chibio-supervisor/          # bin: process mgmt, ControlService, clock trust
  chibio-web/                 # bin: axum, /api/v1, best-effort legacy UI adapter, static UI
  chibioctl/                  # bin: CLI
tools/legacy_harness/         # Python: fake hw modules, trace recorder, vector export → tests/fixtures/
scripts/std/                  # standard Rhai scripts: thermostat, cycle, light, custom/c1..c6
tests/fixtures/               # golden I2C traces, characterisation vectors (JSON)
deploy/                       # deploy script, draft systemd units (installing needs permission)
docs/
app.py, templates/, static/   # legacy, untouched until cutover
```

---

## 6. Concurrency and failure summary (ARCH → new design)
| ARCH issue | Resolution |
|---|---|
| §6.1 the lock can leak | Rust `Mutex` guards are released on unwind. The bus lock covers one burst. A single process owns the bus. |
| §6.2 multi-step protocols not atomic | Per-reactor HAL executor; measurements with `exclusive_optics`. |
| §6.3 generation-counter races | Explicit lifecycle transitions, one thread per script, and a stop flag. No respawning threads. |
| §6.4 gunicorn timeout kills everything | The web service is a separate, stateless process. |
| §6.5 silent thread death leaves actuators on | Script errors are values, and native panics are caught. Failed or hung scripts lose ownership, so the HAL's leases and TTLs safe their actuators. |
| §6.6 inconsistent shared state | One variable store with snapshots under a lock. Each script's `state` is private to its script thread. |
| §6.7 the watchdog only checks the process is alive | The watchdog is gated on executor progress and bus health. |
| §7 one reactor kills all | Per-reactor `Faulted` state, with no process exit. The watchdog is only stopped for global bus faults. |
| a crash or reboot loses everything | Atomic persistence after each handler run, immediate resume, `boot_epoch` re-application, and provisional timestamps until the clock is confirmed. |

---

## 7. Testing strategy
| Level | What | Where |
|---|---|---|
| Unit | types and serde, RPC framing, lease/TTL table, variable store, adapters, lifecycle, persistence (checkpoint write and commit, fallback to the previous checkpoint when the latest has a missing or corrupt file, a truncated manifest or a bad checksum, cleanup of `.tmp` directories, keeping exactly two); data packets (rewriting the newest packet, rolling over at the packet limit, keeping two versions of the newest packet, falling back on a truncated or corrupt latest version, `seq` continuity, a crash at every step of the write protocol); the CSV exporter applying `clock_confirmed` corrections | `cargo test` on the dev machine |
| Characterisation | The standard scripts' handlers against the legacy vectors (JSON) for `RegulateOD`, `Zigzag` and `Thermostat`, through a mocked variable store | dev machine |
| Golden traces | Drivers on `FakeBus` against the legacy register traces (JSON) | dev machine |
| HAL core | executors, the bus lock never held across a sleep, retries, `Faulted`, lease and TTL expiry, watchdog gating, `boot_epoch`; fault injection | dev machine |
| Scripts on the simulator | The script runtime on virtual time: a 48 h standard experiment, the thermostat running alongside the cycle, resume with a gap (`dt`/`missed`), device-ID mismatch, resume with an unconfirmed clock (`dt_reliable`, tentative records, the `clock_confirmed` correction, the unresolved multi-segment case), a runaway, hung or failing script with the other scripts unaffected, stop/start within one cycle, and API writes during `sleep` | dev machine; `chibioctl script test` for user scripts |
| Full stack on the simulator | All binaries as real processes with `--backend sim`. Kill tests: kill -9 a reactor process, the HAL or the web, and check that the other reactors are unaffected and the killed part recovers. A `Faulted` M3 while M0–M2 and M4–M7 continue. The time-confirmation flow. | dev machine; also on the device with the sim backend |
| On-device tests | Cross-compiled `cargo test` binaries for the drivers on armv7 (FakeBus). Hardware-in-the-loop with `chibioctl` on M0, with the legacy service stopped. Read-only checks first; actuation needs your OK on the physical setup. | device |

---

## 8. Migration strategy
1. Build the new stack in the Cargo workspace next to the untouched legacy
   code. The device checkout stays on `master` and runs the legacy service.
2. Validate on the device by stopping `chibio.service` temporarily and running
   the new binaries by hand from `/root/chibio/bin/`. This is allowed: I may
   control `chibio.service` and run processes from `/root/chibio`.
3. **Cutover (needs permission):**
   * install `chibio-control.service` and `chibio-web.service`;
   * disable `chibio.service` (keeping it, for rollback);
   * `RuntimeDirectory=chibio`.
4. **Rollback:** disable the new units and re-enable `chibio.service`.
5. After a period of stable running, remove the legacy code.

The legacy code is **not** hotfixed in the meantime (D10, decided).

---

## 9. Phases and work packages
**Dep** = prerequisites, **Out** = deliverables, **Done** = acceptance
criteria. Work packages in the same phase with no dependency between them can
run in parallel, on separate agents in separate worktrees.

**Branching and integration**
* **`rust` is the integration branch** for this refactor. It starts from
  `master` plus this plan. `master` keeps the legacy code that runs on the
  device until cutover (§8).
* **Each work package is done on its own feature branch**, created from the
  current `rust`, e.g. `rust-wp-2.1-rpc`, and in its own worktree.
* **A work package is merged back into `rust`** only when its "Done" criteria
  are met, its tests pass, and the work has been reviewed. Contract changes
  (Phase 1 types and traits) need your sign-off before the merge, because
  the other work packages build on them.
* **Parallel work packages rebase onto `rust`** after an upstream merge
  touches something they depend on.
* **`rust` is merged into `master` at cutover** (WP 6.2).

**Research: prior robustness work in a fork.** A GitHub fork of the legacy
software reportedly tried to survive failing reactors: it reset the bus and
ignored the failed reactors. Its approach (the detection heuristics, the
recovery sequence, what worked and what didn't) is analysed in
`docs/research/FORK-ROBUSTNESS.md` and fed into the fault model (§5.2.4) and
the HAL (WP 2.2).

### Phase 0 — Foundations
**WP 0.1 Workspace and toolchain** *(lead)*
* Dep: the toolchain installed on the dev machine.
* Out:
  * the Cargo workspace with empty crates;
  * `.cargo/config.toml` for the armv7 target;
  * `deploy/deploy.sh`, which builds with `cargo zigbuild --release` and copies to `chibio:/root/chibio/bin/`;
  * `.gitignore` (`target/`, `bin/`, `experiments/`, `state/`, `__pycache__/`);
  * `docs/DEVELOPMENT.md`.
* Done: a hello-world binary built for armv7 runs on the device from `/root/chibio/bin`; a cross-compiled `cargo test` binary also runs there; a minimal tarpc client and server pair over a Unix socket builds for armv7/musl and runs on the device. If it doesn't, record that and switch D3 to the fallback.

**WP 0.3 Rhai spike** *(parallel with 0.2)*
* Dep: 0.1.
* Out: a small binary embedding Rhai with `sync`, cross-compiled and run on the device. It measures:
  * the binary size;
  * the RSS with 4 scripts loaded;
  * the per-handler overhead.

  It also checks:
  * a thread per script with `sleep`;
  * abort through the progress callback and the stop flag;
  * catching panics in native functions;
  * saving and restoring `state` (extending §5.4.10);
  * a prototype of the thermostat ported as a script.
* Done: the findings are added to §5.4.10, and any changes to the script API are fed into WP 1.2.

**WP 0.2 Legacy harness** *(Python; parallel with Phase 1)*
* Dep: none.
* Out:
  * `tools/legacy_harness/`: fake `Adafruit_GPIO.I2C`, `Adafruit_BBIO.GPIO` and `smbus2` modules injected through `sys.modules`, plus a register-level reactor model, so that the legacy `app.py` imports unchanged;
  * a trace recorder;
  * an exporter that writes `tests/fixtures/golden/*.json` (traces) and `tests/fixtures/vectors/*.json`.

  The traces cover `turnEverythingOff`, `setPWM` for each output type, the laser DAC, `AS7341Read`/`GetLight`, `MeasureTemp` (all three thermometers), `GetID` and LED-version detection.

  The characterisation vectors cover `RegulateOD`, `Zigzag` and `Thermostat`: sequences of inputs, with the outputs and state recorded. They must cover the integrators, the clamps, the cycle%5 flush and the pastpumping check.
* Done: the fixtures are deterministic, documented, and regenerated by one command.

### Phase 1 — Contracts *(serial; lead + user review; the gate for Phase 2)*
**WP 1.1 Types and traits.** `chibio-api` (merging `chibio-types` and
`chibio-hal-api`), `chibio-clock`, the backend abstraction of
`chibio-hal-core`, the variable-store types (variable metadata, ownership,
snapshots), and the `ReactorControl` and `ControlService` traits. (The adapter
trait is internal to WP 2.4.) These have rustdoc covering
units, ranges, timeouts, errors and thread-safety, and contain no
implementations.
**Done:** you have reviewed and approved them.

**WP 1.2 Specifications.**
* `docs/RPC.md`: framing, enums, error mapping, versioning.
* `docs/STATE.md`: the checkpoint format v1, resume, the record and packet format, the packet write and recovery protocol, and the CSV export.
* `docs/SAFETY.md`: the thermal interlock and the actuator envelope (§5.2.3a), lease and TTL values, the fault state machine, the
  watchdog policy (legacy timing), clock trust and provisional data.
* `docs/SCRIPTING.md`: the script API for users:
  * the declarations (`export`, `own`, `option`, `on`);
  * the events and the `ev` fields;
  * the native functions;
  * `sleep` semantics;
  * the `state` namespace: declaration through defaults, type rules, how it is committed and restored, and the allowed types;
  * the limits and deadlines;
  * the naming of raw variables;
  * worked thermostat and turbidostat examples.

**Done:** you have approved them.

### Phase 2 — Building blocks *(parallel after Phase 1)*
**WP 2.1 RPC**
* Dep: 1.x.
* Out:
  * `chibio-rpc`: the tarpc wiring (§5.1);
  * tarpc service definitions for the HAL, `ReactorControl` and `ControlService`;
  * blocking facades.
* Done:
  * the tests cover round-trips of every message type, deadlines, the server dying mid-call, reconnecting and concurrent clients;
  * the cross-compiled armv7/musl build runs on the device, and the latency of a call there is measured and recorded.

  If tarpc fails the build or is unworkable, implement the hand-rolled fallback from §5.1 instead, with the same acceptance criteria.

**WP 2.2 HAL core and real drivers**
* Dep: 1.x, 0.2.
* Out:
  * `chibio-hal-core`;
  * `chibio-hal` (drivers, bus, gpio, watchdog, fault model);
  * `FakeBus` with chip models.
* Done:
  * the driver traces match the golden fixtures, with documented intended differences allowed;
  * every row of §5.2.3 and §5.2.4 has a fault-injection test;
  * every thermal-interlock condition and actuator-envelope rule in §5.2.3a has a test;
  * no `process::exit` outside `main`.

**WP 2.3 Simulator and virtual clock**
* Dep: 1.x.
* Out: `chibio-sim`, `VirtualClock`, and the virtual-time coordinator that advances time when every participant is blocked (§5.4.4).
* Done: a simple test driver holds OD near its target in a simulated 24 h; every fault-injection hook works.

**WP 2.4 Device variable store and raw adapters**
* Dep: 1.x.
* Out:
  * the variable store (metadata, ownership, snapshots, validation);
  * the adapters from §5.4.2 (heater TTL renewal, stir spin-up, pump slow PWM, LEDV mixing, temperature sampler, calibration);
  * the measurement functions.
* Done: unit tests against the simulator, including a `boot_epoch` re-apply; the adapters stop renewing when the owner is marked unhealthy.

### Phase 3 — The reactor runtime and scripts
**WP 3.1 Script runtime**
* Dep: 0.3, 2.3, 2.4.
* Out:
  * the Rhai engine set-up (limits, registered API, the loading phase with no hardware functions);
  * a thread per script, with an event queue;
  * the `every`/`after` timers, the event argument and the missed-run rules;
  * `sleep`;
  * the stop flag and termination;
  * the deadlines and the liveness rule;
  * the `state` namespace with a working copy and commit or rollback, declaration through the top-level defaults, and type enforcement;
  * the loader rule against top-level `let`;
  * direct device-variable access (§5.4.3): the namespace resolver, shared handles, the indexer get and set with ownership, type and range checks, and the shadowing rule.
* Done:
  * the runtime behaviour in §5.4.3–§5.4.6 is covered by tests on virtual time;
  * a runaway script, a hung handler and a failing script each end in `Failed` while the other scripts carry on;
  * a restore after a mid-handler kill discards the uncommitted `state` changes.
  * regression tests pin the Rhai behaviours this relies on: shared resolver values are writable, and resolver lookups work inside helper functions.

**WP 3.2 Experiment coordinator, persistence, recording, API**
* Dep: 3.1.
* Out:
  * the per-reactor run lifecycle and coordinator inside an experiment folder, with ownership validation at start and script source snapshots at the first start;
  * the checkpoint writer and loader (§5.4.8), including the fallback to the previous checkpoint;
  * resume;
  * the packet writer and reader (§5.4.11) with recovery;
  * the CSV exporter;
  * the `manual` owner;
  * the `ReactorControl` implementation (in-process).
* Done: tests for resume with a gap, device-ID mismatch, provisional data and its correction after an unconfirmed resume, stop/start within one cycle (the ARCH §6.3 regression), and API calls not blocking while a script sleeps or measures.

**WP 3.3 Standard script library**
* Dep: 3.1 (written against `docs/SCRIPTING.md`, so drafting can start after 1.2), 0.2.
* Out: `scripts/std/`:
  * `thermostat.rhai`;
  * `cycle.rhai` (OD measurement, turbidostat, chemostat, zigzag, fluorescence);
  * `light.rhai`;
  * `custom/c1..c6.rhai` (D11);
  * a test harness that replays the legacy characterisation vectors against the scripts' handlers, with a mocked store.
* Done:
  * the vectors pass within float tolerance;
  * a 48 h simulated standard experiment produces valid packets and a correct CSV export;
  * `chibioctl script test <file> --sim <duration>` exists (it can be stubbed in-process until 4.2).

### Phase 4 — Processes
**WP 4.1 Binaries and wiring**
* Dep: 2.1, 2.2, 3.2.
* Out: the `chibio-hal` binary (`--backend real|sim`) and the `chibio-reactor` binary, wired over RPC.
* Done: the Phase 3 scenarios pass in shortened form over RPC with the sim HAL.

**WP 4.2 Supervisor, clock trust and CLI**
* Dep: 4.1.
* Out:
  * `chibio-supervisor`, including experiment management: `create_experiment`, `end_experiment`, `state/current_experiment.json`, folder naming, and the fallback scan when the pointer is missing or corrupt;
  * `chibioctl`.
* Done: the full-stack kill tests and the clock-trust tests pass on the simulator; an experiment created with M0 that M2 joins later, and that is then ended, gives the documented folder tree; after a supervisor restart the current experiment's runs resume.

### Phase 5 — Web
**WP 5.1 Web service**
* Dep: 4.2 (it can start earlier against fake trait implementations).
* Out: `chibio-web`: `/api/v1`, the best-effort legacy UI adapter, and the small UI additions (§5.6); `docs/UI-ADAPTER.md`, listing the legacy features that are approximated or missing.
* Done: API tests cover every endpoint against the simulated stack; with the legacy UI on the simulated stack, a standard experiment can be created, started, adjusted, stopped and ended; the time-confirm flow works end to end. Perfect fidelity to the legacy UI is not required.

**Follow-up project (not part of this plan):** the UI redesign, built on `/api/v1`.

### Phase 6 — On the device
**WP 6.1 Validation** *(needs you for anything that actuates)*
* Memory and CPU of the full stack.
* Watchdog jitter.
* Read-only HIL tests on M0.
* Actuation tests, after you confirm the physical setup.
* A short real run with water or medium.
* **Supervised unplug tests (after all other work packages are done, with the
  user present).** The agent tells the user which reactor to unplug, and when:
  its power, its cable, or both. It then verifies:
  * the single-reactor bus-jam detection, multiplexer reset and slot
    quarantine (§5.2.4);
  * that the other reactor(s) keep running undisturbed;
  * that the run resumes once the reactor is plugged back in.

  This is the only way to exercise single-reactor power loss on real
  hardware, so until then those paths are tested on `FakeBus` and the
  simulator.
* **Reactor crash tests.** Reactors exposed to moisture sometimes crash or
  misbehave electrically. With the legacy software this ends the whole
  experiment on every reactor. Typical patterns:
  * NACKs and timeouts;
  * garbage or stuck register values;
  * the reactor's chips resetting (PWM config lost);
  * the reactor holding the bus;
  * intermittent behaviour that recovers on its own.

  These are reproduced with `FakeBus` and simulator fault injection
  (WP 2.2/2.3), and on hardware as far as possible: the supervised unplug
  tests, and possibly brief power or cable interruptions. They verify that
  only the affected reactor is quarantined and resumes after recovery, and
  that the others continue.
* The time-confirmation and clock-trust paths, which set the device's system
  clock. This is allowed; restore the NTP-synchronised clock afterwards.

**WP 6.2 Cutover** *(needs permission for each change)*
* The units, disabling the legacy unit, and a tested rollback.

```
0.1 ─┬─► 0.3 ───────────────────────────┐
     └─► 1.1 ─► 1.2 ─┬─► 2.1 ───────────┼──────────────────────┐
0.2 ────────────────┼─► 2.2 ───────────┼──────────────────────┼─► 4.1 ─► 4.2 ─► 5.1 ─► 6.1 ─► 6.2
     (0.2 also ─► 3.3)├─► 2.3 ─┐         ▼                      │
                    └─► 2.4 ─┴──────► 3.1 ─► 3.2 ──────────────┘
                                        └──► 3.3 (std scripts)
```
Maximum parallelism: up to four agents in Phase 2. 3.2 and 3.3 can also run
in parallel.

---

## 10. Decisions
| # | Decision | Recommendation / status |
|---|---|---|
| D1 | Process topology: a supervisor binary, or systemd template units (`chibio-reactor@.service`)? | **Decided:** a supervisor binary, which means fewer units needing permission. It also owns clock trust. |
| D2 | Behaviour when the clock is unconfirmed after a restart | **Decided:** resume at once and assume a zero gap; scripts get `ev.dt_reliable`; timestamps in data output are provisional and corrected on confirmation (§5.5). |
| D3 | IPC | **Decided:** `tarpc` over Unix sockets with the JSON codec (§5.1). **Fallback:** a hand-rolled JSON-over-Unix-socket RPC, if tarpc doesn't build for armv7/musl or is unworkable on the device. |
| D4 | On a normal stop, switch everything off? | **Decided:** yes. The watchdog trips anyway when the HAL exits. |
| D5 | Auto-resume after a reactor `Faulted` → Ready? | **Decided:** yes, with a gap note recorded as an event record. |
| D6 | Static musl binary, or glibc 2.28? | **Decided:** musl static. |
| D7 | Paths for data, state and sockets | **Decided for data and state:** `/root/chibio/experiments/` and `/root/chibio/state/current_experiment.json`, both gitignored (§5.4.8). Sockets: `/tmp/chibio` during development, `/run/chibio` in production (needs permission). |
| D8 | Diverge from upstream `HarrisonSteel/ChiBio` | **Decided:** accept. |
| D9 | Hardware watchdog parameters | **Decided:** reuse the legacy timing (50 ms high, ~200 ms period, 2 s start-up wait) as config defaults. The trip time is still unknown, so the design assumes a HAL restart may trip it and fully reset the reactors. |
| D10 | Legacy hotfixes | **Decided:** none. |
| D11 | Port C1–C6 | **Decided:** port them as Rhai scripts in `scripts/std/custom/`, fixing the legacy Python 3 bugs. |
| D12 | Output format | **Decided:** JSON record packets (§5.4.11). CSV only as an export. No compatibility with legacy output. |
| D13 | Language | **Decided:** Rust for the system, Rhai for control loops. Python only for offline tooling. |
| D14 | Apply the confirmed time as an app-level offset, or set the system clock? | **Decided:** set the system clock with `clock_settime` (§5.5). Testing it on the device is allowed; the clock must be restored afterwards. |
| D15 | Manual output commands while a script owns that resource | **Decided:** reject with "controlled by X". |
| D16 | Syntax for device access in scripts | **Decided:** direct access (`heater.duty = u`), through a variable resolver, shared namespace handles and indexer fallback (§5.4.3). Verified to work in helper functions too. |
| D17 | The standard experiment as one `cycle.rhai`, or split into `measure.rhai` + `turbidostat.rhai` + … | **Decided:** one script in v1. Splitting it needs a "variable updated" event, so the turbidostat can react to new OD values, and that is a later event type. |
| D18 | Script sources at experiment start | **Decided:** they are snapshotted into the experiment state, and later edits are ignored. |
| D19 | Missed timer runs | **Decided:** run once. `ev.dt` gives the time since the last run and `ev.missed` the number of skipped runs. |
| D20 | Exceptions to the one-checkpoint-per-minute limit | **Decided:** an immediate checkpoint on experiment start, stop and clean shutdown. |
| D21 | Data flush interval and packet size | **Decided:** 60 s flush (the typical time scale of the experiments) and a 64 KB packet limit, as config defaults. WP 6.1 still measures the write volume (§5.4.11). |
| D22 | Hardware protection | **Decided:** the HAL enforces a thermal interlock (setpoint range 0–50 °C as in the legacy code, IR cut-off at cap + 2 °C, switch-off and lock on stale or implausible readings; a mandatory test profile during implementation sets 35 °C / 36 °C) and the legacy-derived actuator envelope (§5.2.3a). |

---

## 11. Risks
| Risk | Mitigation |
|---|---|
| The watchdog toggling is late because of CPU stalls | A dedicated thread, at most real-time-ish priority (needs permission?), measured in WP 6.1. |
| The HAL is still a single point of failure | Keep it small, test it heavily with fault injection, restart it from the supervisor, and rely on `boot_epoch` recovery and persisted state. |
| Problems with the armv7 musl cross-toolchain | WP 0.1 proves the toolchain end to end before anything else is built. |
| Golden traces are timing-dependent | Record them with no faults; test retry paths separately. |
| The persisted state is corrupted | Versioned checkpoint directories committed by a manifest with SHA-256 checksums, written last. The latest and the previous checkpoints are kept, with automatic fallback. Plus a schema version and `device_id` binding (§5.4.8). |
| The clock is wrong after boot | Monotonic time for intervals. Provisional data timestamps, corrected on NTP sync or user confirmation (§5.5). Time confirmation when a new experiment is created. |
| The turbidostat behaviour drifts | Characterisation vectors, and a side-by-side simulated comparison before cutover. |
| Script bugs only show at run time (dynamic typing) | The store checks types and ranges on every `set`. `chibioctl script test` on the simulator before deploying. A script that fails repeatedly becomes `Failed` and its outputs go safe. |
| A handler interrupted mid-`sleep` repeats work on resume | `state` changes are committed only when a handler completes. The standard scripts are written so that re-running a cycle from the top is harmless. |
| Damaging the hardware: an overheated heating element, or over-driven actuators | A thermal interlock and an actuator envelope in the HAL, below all scripts (§5.2.3a). Strict heater and stirring rules for testing on the device (`CLAUDE.md`). |
| eMMC wear from rewriting packets (~46 MB a day per reactor with 64 KB packets) | The flush interval and packet size can be configured. WP 6.1 measures it, and the defaults are revisited (D21). |
| Rhai on armv7: size and speed | WP 0.3 measures this early. Control loops do very little compute per minute. |
| Agents diverge from the contracts | Phase 1 is a review gate. Traits are compiled and shared. CI runs `cargo test`, `clippy` and the fixtures. |
