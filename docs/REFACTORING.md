# Chi.Bio OS — Refactoring Plan

**Status: DRAFT v0.2.** This plan is still being worked out. Section 10 lists
the decisions that are still open, and nothing should be implemented until
they are settled.

This plan builds on [ARCHITECTURE.md](ARCHITECTURE.md), which describes the
current system and is cited below by its section numbers (e.g. "ARCH §6.1").
The plan is meant to become detailed enough that each work package in §9 can be
handed to a separate agent or developer. Each work package states what it
depends on, what it delivers and when it is done.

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
| G1 | Separate the web UI from experiment control | Separate services. The web UI holds no hardware state and no experiment state. |
| G2 | Make the system robust to failures | Each reactor and each control loop is its own fault domain. Leases and time-to-live limits are enforced by the HAL. Experiment state is persisted and resumed. |
| G3 | Fix the fragile locking | One process owns the I2C bus. Inside it, each reactor has its own serial executor, and the bus lock is scoped. |
| G4 | Make the control loop easier to extend | Control loops are independent `Controller`s. The measurement cycle is extended through `CycleModule`s. Both are written as plain state machines with no threads or sleeps inside. |
| G5 | Make the system testable | The hardware sits behind traits. There is a simulator, a fake I2C bus, and deterministic simulated time. Characterisation tests run against the legacy code. |

### Non-goals (for now)
* **Security and authentication.** The device is not exposed to the internet.
* **A UI redesign.** The existing `index.html` and `HTMLScripts.js` keep working
  through legacy-compatible endpoints. Small additions are allowed: fault
  banners and the time-confirmation dialog.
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
| Clock | **There is no usable RTC at boot.** The journal for the current boot starts at 2019-02-14, before NTP synced. `systemd-timesyncd` is active. | The clock must not be trusted until it is synchronised or confirmed by a user (§5.5). |
| Hardware watchdog | Toggled every ~0.2 s by the legacy code, which says "at least once per second" | Restarting the HAL process trips it, and every reactor powers down. Recovery must handle that (§5.2.7). |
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
`/root/chibio` and `/tmp`. Every other change, including systemd units, `/run`,
`/etc` and setting the system clock, needs explicit permission for that change.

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

As a `Controller` above the HAL, it is tested against the simulator like
every other loop. The HAL only guarantees that the heater is off within its
TTL if the thermostat stops.

### 3.4 Per-reactor processes, and the web/control-loop blocking concern
**One process per present reactor** (`chibio-reactor`). It hosts that reactor's
control loops, each **on its own thread**:
* thermostat (30 s);
* measurement cycle (60 s);
* manual-control holder (§5.4.6).

Being in one process lets the loops share a per-reactor **blackboard**. For
example, the thermostat's MPC term needs the current pump-1 rate from the
cycle. Separate processes isolate reactors from each other.

**The web never waits on a control loop:**
* **Reads** (status, history) are served from snapshots that the loops
  publish to the blackboard. Building one only takes a short read lock.
* **Configuration changes** are validated and queued to the target loop. They
  are acknowledged at once and applied at the loop's next step.
* **Manual hardware commands** run on the API thread, directly against the HAL.
  * Measurements are always allowed. They are atomic HAL operations.
  * Output changes are allowed only for resources that no running loop holds
    (§5.4.6).

  A slow HAL operation then delays only that HTTP request, not a control loop.
* **Long manual jobs**, such as device characterisation, run as their own
  temporary `Controller`.

Fault isolation inside a reactor process:
* **A panic in one loop** is caught. Its leases are released, so the HAL safes
  those actuators. The loop is restarted from its persisted state, with
  backoff. The other loops keep running.
* **A hang.** Every step has a deadline. A step that overruns marks the loop
  as hung. Its leases expire, so the HAL safes its actuators. Then the
  supervisor restarts the whole reactor process, because a thread can't be
  killed. The other loops resume from persisted state within seconds. **Other
  reactors are never affected.**

### 3.5 Persist state every iteration and resume → **Agree; this makes global faults survivable**
These survive as pauses rather than lost experiments:
* HAL crashes, watchdog trips, power cuts and reboots;
* any loop or reactor-process crash.

They survive because state is persisted atomically after every step and
re-applied on resume. The details are in §5.4.5:
* a device-ID check before resuming;
* handling the gap in time;
* the clock trust gate (§5.5).

### 3.6 Language: Rust (D13, tentatively decided)
* **Hardware access is easy** (§2.1). Cross-compiling is routine (§2.2).
* Rust fits well: no GC pauses near the watchdog, tiny processes, and typed
  state machines for the control loops.
* **Extensibility (G4).** Control loops are plain `step()` state machines that
  call trait methods, so they are as easy to write in Rust as in Python.
* **Python remains offline only.** The legacy harness (WP 0.2) imports the old
  `app.py` against fake hardware. It exports golden I2C traces and controller
  characterisation vectors as JSON fixtures, which the Rust tests replay.
* **The RPC stays language-neutral** (JSON, §5.1), so scripts and tests can
  still talk to the system from Python or `socat` if needed.

### 3.7 Additions beyond the proposal
1. **A supervisor**, which starts and restarts the HAL and the reactor
   processes and owns the clock trust state.
2. **Deterministic simulated time.** Control loops never sleep; they return
   their next wake time. A test runtime can then drive several loops and the
   simulator physics from a single thread on virtual time. A 48 h experiment
   takes seconds and is reproducible.
3. **Golden traces and characterisation vectors** from the legacy code (WP 0.2).
4. **The `chibioctl` CLI**, for poking at the HAL and the reactors.

---

## 4. Target architecture overview

```
 Browser (legacy UI + time-confirm dialog)          chibioctl (CLI, tests)
     │ HTTP                                              │
     ▼                                                   │ RPC: JSON over Unix sockets
 ┌──────── chibio-web (axum) ────────┐                   │
 │ stateless; legacy routes + /api   │                   │
 └───────────────┬───────────────────┘                   │
                 │ RPC                                   │
 ┌───────────────▼───────────────────────────────────────▼───────────────────────┐
 │ chibio-supervisor  (spawns/monitors children; ControlService; clock trust)     │
 │   ├── chibio-hal ── owns /dev/i2c-2 + GPIO                                     │
 │   │     RPC threads → per-reactor executor threads → Bus (scoped lock)         │
 │   │     safety thread (leases/TTL) · watchdog thread                           │
 │   ├── chibio-reactor M0 ─┬ thread: Thermostat        (lease {HEAT})            │
 │   │                      ├ thread: Cycle             (lease {STIR,PUMP1,PUMP2})│
 │   │                      │          └ CycleModules: od, turbidostat, zigzag,   │
 │   │                      │            chemostat, fluorescence, light, custom   │
 │   │                      ├ thread: Manual            (leases on demand)        │
 │   │                      ├ blackboard (snapshots) · persistence writer         │
 │   │                      └ API threads (ReactorControl) ── never block loops   │
 │   └── chibio-reactor M1 … (one per present reactor)                            │
 └────────────────────────────────────────────────────────────────────────────────┘
   /root/chibio/state/<slot>/*.json (atomic)     /root/chibio/data/<start>_<slot>_data.csv
```

| Caller | Callee | Interface |
|---|---|---|
| web, chibioctl | supervisor | `ControlService`: list reactors (with socket paths), rescan, health, time status, confirm time |
| web, chibioctl | reactor Mx | `ReactorControl`: status, history, config, lifecycle, manual commands |
| reactor Mx | hal | `Reactor` trait for slot Mx (lease-checked) |
| supervisor | hal | `Controller` trait: scan, health |

---

## 5. Component designs

### 5.1 RPC (`crates/chibio-rpc`)
**Framing**
* Unix domain sockets.
* Each frame is a 4-byte big-endian length followed by UTF-8 JSON.

**Messages**
* Each service defines a Rust request enum and a response enum, serialised
  with serde:
  * requests use `#[serde(tag = "method", content = "params")]`;
  * responses look like `{"ok": …}` or
    `{"err": {"kind": "ReactorFault", "message": …, "data": …}}`.
* The envelope is `{"v": 1, "id": n, "timeout_ms": t, "req": {...}}`.

**Server**
* One thread per connection. There are few clients.
* It dispatches to a trait object.

**Client**
* A struct that implements the same trait by sending requests.
* Every call has a timeout and reconnects lazily.
* It maps a lost connection to `Unavailable`.
* It never retries automatically, because operations are not idempotent in
  general.

**Events**
* There are none in v1. Clients poll.

**Why not `tarpc`, gRPC or bincode?**
JSON keeps the protocol language-neutral and debuggable (Python tests, `socat`).
The message rate is tiny.

**Socket directory**
* Configurable.
* For development: `/tmp/chibio/`.
* For production: `/run/chibio`, through systemd `RuntimeDirectory=`, which
  needs permission (D7).

### 5.2 HAL (`crates/chibio-hal`, binary `chibio-hal`)

#### 5.2.1 Trait sketch (the final form is decided in WP 1.1)
```rust
pub enum Output   { Led(Led), Uv, Laser650, Stir, Heat }          // physical only; Led = A..I
pub enum Resource { Output(Output), Pump(PumpId) }               // PumpId = 1..=4
pub enum ReactorState { Absent, Ready, Faulted { reason: String } }

pub struct ReactorInfo {
    pub slot: Slot, pub state: ReactorState, pub device_id: Option<String>,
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
    fn slots(&self) -> Vec<Slot>;
    fn reactor(&self, slot: Slot) -> Arc<dyn Reactor>;
    fn scan(&self, slot: Option<Slot>) -> Result<BTreeMap<Slot, ReactorInfo>>;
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
force-release leases, all-off for a slot, and reset a fault.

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
* **RPC threads** submit operations to their slot's **executor** (a thread with a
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

#### 5.2.4 Fault model (replaces every `os._exit`)
| Failure | Response | Scope |
|---|---|---|
| A transient I2C error | Retry the burst up to 3 times with backoff of 10, 20 and 40 ms. | operation |
| Retries exhausted, or a PWM read-back mismatch after retries | The operation fails with `Bus`. The slot's failure counter increments. | operation |
| N consecutive failed operations on a slot (default 5), or the internal thermometer stops responding | The slot becomes `Faulted`. The HAL makes one best-effort all-off attempt and drops its leases. Every later operation fails with `Faulted`, until `scan(slot)` succeeds again, which re-initialises the chips and bumps `boot_epoch`. | **one reactor** |
| The multiplexer won't switch or verify | Retry; then reset the multiplexer through P8_15. Bus health degrades. | bus |
| The bus is unrecoverable for longer than T (10 s), or an executor is stuck (§5.2.6) | `BusFault`. Stop kicking the watchdog, which powers down every reactor. Keep trying to recover, and kick again once healthy. | **global (deliberate)** |
| A request for an absent or faulted slot | Return an error. The process never exits. | call |

#### 5.2.5 Recovery after a watchdog trip or a HAL restart
The rule: **a slot's chips are (re)initialised every time the slot goes from
not-Ready to Ready.** That covers HAL start, `scan`, recovery from `Faulted`,
and a detected power loss: PCA9685 MODE1 or the prescaler reading back their
defaults is checked on `renew`.

Every such transition bumps `boot_epoch`. Reactor processes watch it and
re-apply all their desired outputs. That makes recovery automatic and
idempotent, and fixes the PWM-frequency-after-power-loss bug noted in
`setPWM`.

#### 5.2.6 Watchdog policy
* The watchdog thread toggles P8_11 every 200 ms **only while the HAL is
  healthy**. Healthy means:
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
  * absent slot;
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
  4. Spawn one `chibio-reactor --slot Mx` per Ready slot.
* **Monitoring:** it watches its children by exit status and a periodic
  `ping`.
  * A dead reactor process is respawned with backoff. Before that, the
    supervisor force-releases that slot's leases through `HalAdmin`.
  * If the HAL dies, it is respawned. Reactor processes keep their state, see
    `Unavailable`, and recover when the HAL returns (§5.2.5).
* **Rescanning:** every 60 s and when asked. New slots get a process. Processes
  whose slot has become Absent stay alive in `WaitingForReactor`.
* **It serves `ControlService`:**
  * `list_reactors()`, which includes each reactor's socket path;
  * `rescan()`;
  * `health()`;
  * `restart_reactor(slot)`;
  * `time_status()`;
  * `confirm_time(epoch_ms)`.
* **On SIGTERM:** reactor processes persist their state and exit, then the HAL
  switches every slot off and exits (D4).

### 5.4 Reactor process (`crates/chibio-control`, binary `chibio-reactor`)

#### 5.4.1 `Controller`: an independent control loop
```rust
pub enum Wake { After(Duration), At(Instant), Idle }   // Idle: only config/lifecycle events wake it

pub trait ControlLoop: Send {
    fn name(&self) -> &'static str;                       // persistence key, log prefix
    fn resources(&self) -> Vec<Resource>;                  // leased while running
    fn needs_wall_clock(&self) -> bool;                    // gated by clock trust (§5.5)
    fn apply_config(&mut self, cfg: &serde_json::Value) -> Result<()>;
    fn start(&mut self, cx: &mut Ctx) -> Result<Wake>;
    fn resume(&mut self, cx: &mut Ctx, gap: Option<Duration>) -> Result<Wake>;
    fn step(&mut self, cx: &mut Ctx) -> Result<Wake>;      // must not sleep; HAL calls allowed
    fn stop(&mut self, cx: &mut Ctx);
    fn save(&self) -> serde_json::Value;                   // persisted after every step
    fn load(&mut self, v: serde_json::Value) -> Result<()>;
}
// Ctx: lease-scoped Reactor handle, Clock, Blackboard (read all / publish own), terminal log, data recorder.
```
* **The trait name.** It is called `ControlLoop` here so it isn't confused
  with the HAL's `Controller`. The final name is settled in WP 1.1.
* **A long sequence becomes an enum state machine.** For example, the cycle
  goes stir off → settle 5 s → measure → …. The step that turns the stirrer
  off returns `After(5 s)`, and the next step measures.
* **The runtime, one thread per loop:**
  * it renews the loop's lease between steps;
  * it enforces a deadline on each step;
  * it catches panics;
  * it persists the loop's state after each step.
* **Tests.** A `SimRuntime` runs several loops and the simulator physics on one
  thread with virtual time.

#### 5.4.2 Built-in loops
| Loop | Period | Resources | Ports from |
|---|---|---|---|
| `thermostat` | 30 s | `HEAT` | `Thermostat` (PI + MPC). Reads the pump-1 rate from the blackboard. |
| `cycle` | `cycleTime` (60 s) | `STIR`, `PUMP1`, `PUMP2`, plus whatever its modules claim | `runExperiment` phases. Hosts the `CycleModule`s. |
| `manual` | idle | taken on demand | the old manual UI actions (§5.4.6) |
| `characterise` | one-off | the LEDs and the laser | `CharacteriseDevice2` |

#### 5.4.3 `CycleModule`: extending the measurement cycle
The cycle's phases are:

```
PREPARE (stir off) → SETTLE → MEASURE → CONTROL → ACTUATE → WAIT_PUMP2 → RESUME (stir on) → RECORD → WAIT
```

A `CycleModule` gets these hooks:
* `measure(cx, &mut Measurements)`;
* `control(cx, &Measurements, &mut ActuationPlan)`;
* `record(&Measurements, &mut Row)`;
* `on_start`, `on_resume(gap)` and `on_stop`;
* `save`/`load`.

The modules are:
* `od`: 4× laser measurement and calibration;
* `turbidostat` (`RegulateOD`);
* `chemostat`;
* `zigzag`;
* `fluorescence` (FP1–FP3);
* `light`: optogenetic actuation, on after measuring and off at the end of
  the cycle;
* `custom` (C1–C6).

Each `ActuationPlan` entry must be claimed by exactly one module, and claims
are checked when the experiment starts. The resources a cycle holds are the
union of its modules' claims.

**Extension rule:** something that needs its own timing is a `ControlLoop`.
Something that fits the measure–control–record rhythm is a `CycleModule`.

The algorithms themselves are **pure functions** in `control::algorithms`:
`(state, inputs) → (state, outputs)`. The modules call them. They are tested
against the legacy characterisation vectors (WP 0.2).

#### 5.4.4 Lifecycle (per reactor)
```
WaitingForReactor ─(slot Ready)─► Idle ─start─► Running ─stop─► Stopping ─► Idle
       ▲                           ▲               │  ▲
       │                           │               │  └── resume (persisted Running) ◄── AwaitingTime (§5.5)
       └── slot Absent ◄───────────┴── Faulted ◄───┘
```
* Start and stop are explicit transitions handled by the coordinator thread.
  Each loop is told to start or stop and finishes its current step. There are
  no generation counters, so ARCH §6.3 cannot happen.
* **On `Faulted` for the HAL slot:**
  * the loops are paused and their state kept;
  * when the slot is Ready again, the coordinator resumes them (D5).
* **On a loop error:**
  * an `Err` from a step is logged to the terminal and the journal, and the
    loop continues with its next step;
  * after K consecutive errors, only that loop goes to `Failed` and its leases
    are released;
  * a panic restarts the loop from its persisted state, with backoff.

#### 5.4.5 Persistence and resume
**Layout:** `state/<slot>/experiment.json` (the lifecycle state and config) and
`state/<slot>/<loop>.json`.
* There is a single writer thread.
* Writes are atomic: write to a temporary file, `fsync`, rename, then `fsync`
  the directory.
* The previous good version is kept as `.bak`.

**What is saved:**
* `schema_version`;
* `device_id`;
* the lifecycle state and the config;
* the state of each loop and module;
* the cycle count;
* `start_wall`;
* the accumulated elapsed experiment time;
* `last_step_wall`;
* the downsampled history (≤ 200 points);
* the terminal log, truncated;
* the CSV path.

**When:** after every loop step and on every config or lifecycle change. That
is a few writes per minute, which is negligible eMMC wear.

**Resume:**
1. Wait until the slot is Ready.
2. **Device-ID check.** If the ID differs, do not resume. Archive the state to
   `state/<slot>/archive/<ts>/` and go to Idle with a clear message.
3. **The clock trust gate** (§5.5). It applies only to loops with
   `needs_wall_clock()`, subject to D2.
4. Call `resume(gap)` on each loop and module:
   * growth estimators skip the gap;
   * the thermostat integrator is kept;
   * minute-counting custom programs advance by the gap.
5. Re-apply all outputs and continue.

Elapsed experiment time is the accumulated time plus the monotonic time since
the resume. It never subtracts wall times across a reboot.

**CSV:** the legacy columns and file names are kept, always with a header, in
append mode and flushed after each row. The directory is configurable and
defaults to `/root/chibio/data/` (D7). Resume and fault events go to
`<start>_<slot>_events.log` (D12).

#### 5.4.6 The API and manual control (`ReactorControl`)
* **API threads** serve `status()`, `history()` and `events()` from blackboard
  snapshots, taken under short read locks.
* **`set_config`** and the lifecycle commands are validated, then sent to the
  coordinator or the loop. They return as soon as they are queued, with the new
  version number. The UI sees the effect on its next poll.
* **Manual output commands** (LED toggle, stirring, pump direction, and so on)
  go to the `manual` loop.
  * It takes leases on demand for resources that no running loop holds, and
    keeps them renewed. TTL outputs are re-set periodically.
  * A request for a resource held by another loop is rejected with
    `ResourceBusy {holder}`. The UI shows "controlled by turbidostat".
  * When an experiment starts, `manual` gives up the resources the experiment
    needs. That matches the legacy `turnEverythingOff` at start.
* **Manual measurements** (MeasureOD/Temp/FP, GetSpectrum) run on the API thread
  directly against the HAL. They are atomic and use `exclusive_optics`. They
  are allowed at any time, and only that HTTP request waits.

### 5.5 Clock trust and user time confirmation
* **The trust state** is owned by the supervisor. It is one of `Synced`,
  `Unsynced` or `UserConfirmed { offset }`.
  * `Synced` is read from `timedatectl show -p NTPSynchronized`, or
    `/run/systemd/timesync/synchronized`. Both are read-only.
  * The clock is also `Unsynced` if the wall clock is earlier than the newest
    `last_step_wall` in any persisted state, because then it is definitely
    wrong.
* **At start-up, if the state is `Unsynced`:**
  * Reactor processes whose persisted lifecycle state is `Running` go to
    **`AwaitingTime`**. Which loops keep running in the meantime is decision D2.
    The default is none, matching your instruction to hold experiments. The
    recommendation is to let `thermostat` (and stirring) run, because they
    don't need wall time and they keep the culture viable.
  * Starting a new experiment also requires trusted time, because the start
    time names the CSV.
* **The web UI.** When `time_status()` is not trusted and something is waiting
  on it, every page shows a modal:
  * "Device clock is not synchronised. Device time: …. Your time: [browser
    `Date.now()`, editable]";
  * a list of which reactors are waiting to resume;
  * a **Confirm** button, which calls `confirm_time(epoch_ms)`.
* **Applying the confirmed time:** the supervisor stores an **application-level
  offset**, `UserConfirmed { offset }`. Every component reads wall time through
  `Clock`, which applies the offset. The system clock is **not** changed, which
  would need permission (D14).
* **If NTP syncs before anyone confirms**, the system resumes automatically.
* **If NTP syncs after a confirmation**, the offset is dropped, and the
  difference between the two is logged as an event.
* **The gap** is `trusted_now − last_step_wall`. It is passed to
  `resume(gap)` and written to the events log.

### 5.6 Web service (`crates/chibio-web`, axum)
* It is stateless and serves the existing `templates/index.html`. The only
  template expression in it is `url_for` for `HTMLScripts.js`, which becomes a
  static path. It also serves `static/`.
* **Legacy routes** (ARCH §4) are reimplemented against `ControlService` and
  `ReactorControl`.
  * `/getSysdata/` returns the legacy JSON shape, built from the reactor's
    `status()` + `history()`. A JSON-shape comparison test checks it against
    the legacy output.
  * The global `UIDevice` is kept in the web process to start with, which
    matches legacy behaviour. Selecting the reactor per tab is follow-up WP 5.2.
* **New endpoints:** `/api/v1/...` for the time status and confirmation, faults,
  and resource holders.
* **Small UI additions:** the time-confirm modal, fault and "waiting" banners,
  and "controlled by …" on rejected manual commands.

### 5.7 Workspace layout
```
Cargo.toml                    # workspace
crates/
  chibio-types/               # Slot, Output, Band, Resource, ReactorInfo, Spectrum, errors, config (serde)
  chibio-rpc/                 # framing, server, client, service enums
  chibio-hal-api/             # Controller, Reactor, HalAdmin traits + RPC client impls
  chibio-hal-core/            # lease/TTL table, safety logic, executor framework (shared by real + sim)
  chibio-hal/                 # bin: drivers, bus, gpio, watchdog, fault model, --backend {real,sim}
  chibio-sim/                 # physics + SimController/SimReactor + fault injection
  chibio-clock/               # Clock trait, SystemClock (+trusted offset), VirtualClock
  chibio-control/             # bin chibio-reactor: runtime, ControlLoops, CycleModules, algorithms,
                              #   blackboard, persistence, datalog, ReactorControl API
  chibio-supervisor/          # bin: process mgmt, ControlService, clock trust
  chibio-web/                 # bin: axum, legacy adapter, static UI
  chibioctl/                  # bin: CLI
tools/legacy_harness/         # Python: fake hw modules, trace recorder, vector export → tests/fixtures/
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
| §6.3 generation-counter races | Explicit lifecycle transitions and one thread per loop. No respawning threads. |
| §6.4 gunicorn timeout kills everything | The web service is a separate, stateless process. |
| §6.5 silent thread death leaves actuators on | Panics are caught, failed or hung steps are detected, and HAL leases and TTLs safe the actuators. |
| §6.6 inconsistent shared state | Snapshots are published under locks, and loops own their own state. |
| §6.7 the watchdog only checks the process is alive | The watchdog is gated on executor progress and bus health. |
| §7 one reactor kills all | Per-reactor `Faulted` state, with no process exit. The watchdog is only stopped for global bus faults. |
| a crash or reboot loses everything | Atomic per-step persistence, resume, `boot_epoch` re-application and the clock trust gate. |

---

## 7. Testing strategy
| Level | What | Where |
|---|---|---|
| Unit | types and serde, RPC framing, lease/TTL table, lifecycle, persistence (atomicity, schema), algorithms | `cargo test` on the dev machine |
| Characterisation | `control::algorithms` against the legacy vectors (JSON) for `RegulateOD`, `Zigzag` and `Thermostat` | dev machine |
| Golden traces | Drivers on `FakeBus` against the legacy register traces (JSON) | dev machine |
| HAL core | executors, the bus lock never held across a sleep, retries, `Faulted`, lease and TTL expiry, watchdog gating, `boot_epoch`; fault injection | dev machine |
| Loops on the simulator | `SimRuntime` with virtual time: a 48 h turbidostat run, the thermostat running alongside it, resume with a gap, device-ID mismatch, `AwaitingTime`, a panicking or hung loop with the other loops unaffected, stop/start within one cycle | dev machine |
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

**Optional phase 0b (D10).** If experiments must run on the legacy code during
the refactor, apply minimal hotfixes to `app.py`:
* `with lock`;
* no `os._exit` for a single absent reactor;
* fix the stop/start race.

---

## 9. Phases and work packages
**Dep** = prerequisites, **Out** = deliverables, **Done** = acceptance
criteria. Work packages in the same phase with no dependency between them can
run in parallel, on separate agents in separate worktrees.

### Phase 0 — Foundations
**WP 0.1 Workspace and toolchain** *(lead)*
* Dep: the toolchain installed on the dev machine.
* Out:
  * the Cargo workspace with empty crates;
  * `.cargo/config.toml` for the armv7 target;
  * `deploy/deploy.sh`, which builds with `cargo zigbuild --release` and copies to `chibio:/root/chibio/bin/`;
  * `.gitignore` (`target/`, `bin/`, `data/`, `state/`, `__pycache__/`);
  * `docs/DEVELOPMENT.md`.
* Done: a hello-world binary built for armv7 runs on the device from `/root/chibio/bin`; a cross-compiled `cargo test` binary also runs there.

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
**WP 1.1 Types and traits.** `chibio-types`, `chibio-hal-api`, `chibio-clock`, and
the `ControlLoop`/`CycleModule`/`Ctx` traits in `chibio-control`, plus the
`ReactorControl` and `ControlService` traits. These have rustdoc covering
units, ranges, timeouts, errors and thread-safety, and contain no
implementations.
**Done:** you have reviewed and approved them.

**WP 1.2 Specifications.**
* `docs/RPC.md`: framing, enums, error mapping, versioning.
* `docs/STATE.md`: persistence schema v1, resume, CSV contract, events log.
* `docs/SAFETY.md`: lease and TTL values, the fault state machine, the
  watchdog policy, clock trust.

**Done:** you have approved them.

### Phase 2 — Building blocks *(parallel after Phase 1)*
**WP 2.1 RPC**
* Dep: 1.x.
* Out: `chibio-rpc`, plus RPC client implementations of all traits.
* Done: the tests cover round-trips, timeouts, the server dying, reconnecting and concurrent clients; a Python interop smoke test passes; latency on the device is measured.

**WP 2.2 HAL core and real drivers**
* Dep: 1.x, 0.2.
* Out:
  * `chibio-hal-core`;
  * `chibio-hal` (drivers, bus, gpio, watchdog, fault model);
  * `FakeBus` with chip models.
* Done:
  * the driver traces match the golden fixtures, with documented intended differences allowed;
  * every row of §5.2.3 and §5.2.4 has a fault-injection test;
  * no `process::exit` outside `main`.

**WP 2.3 Simulator and virtual clock**
* Dep: 1.x.
* Out: `chibio-sim`, `VirtualClock` and `SimRuntime`.
* Done: a reference loop holds OD near its target in a simulated 24 h; every fault-injection hook works.

**WP 2.4 Algorithms and modules**
* Dep: 1.x, 0.2.
* Out:
  * `control::algorithms`;
  * every `CycleModule`;
  * the `thermostat` loop logic;
  * the LEDV mixer.
* Done: the characterisation vectors pass within float tolerance; C1–C6 are ported (with the legacy Python 3 bugs fixed), or explicitly deferred (D11).

### Phase 3 — The reactor runtime
**WP 3.1 Runtime, lifecycle, persistence, data logging**
* Dep: 2.3, 2.4.
* Out:
  * the loop runtime (threads, deadlines, panic catching, lease renewal);
  * the coordinator and lifecycle;
  * the blackboard;
  * persistence;
  * the CSV and events log;
  * the `manual` and `characterise` loops;
  * the `ReactorControl` implementation (in-process).
* Done: every test in the "Loops on the simulator" row of §7 passes; the CSV is byte-compatible in format with the legacy one.

### Phase 4 — Processes
**WP 4.1 Binaries and wiring**
* Dep: 2.1, 2.2, 3.1.
* Out: the `chibio-hal` binary (`--backend real|sim`) and the `chibio-reactor` binary, wired over RPC.
* Done: the Phase 3 scenarios pass in shortened form over RPC with the sim HAL.

**WP 4.2 Supervisor, clock trust and CLI**
* Dep: 4.1.
* Out: `chibio-supervisor` and `chibioctl`.
* Done: the full-stack kill tests and the clock-trust tests pass on the simulator.

### Phase 5 — Web
**WP 5.1 Web service**
* Dep: 4.2 (it can start earlier against fake trait implementations).
* Out: `chibio-web`: the legacy routes, `/api/v1`, the time-confirm modal and the banners.
* Done: every legacy UI action works against the simulated stack; the `/getSysdata/` shape test passes; the time-confirm flow works end to end.

**WP 5.2 (follow-up)** Explicit reactor selection in the UI.

### Phase 6 — On the device
**WP 6.1 Validation** *(needs you for anything that actuates)*
* Memory and CPU of the full stack.
* Watchdog jitter.
* Read-only HIL tests on M0.
* Actuation tests, after you confirm the physical setup.
* A short real run with water or medium.
* A pulled-cable test, if you agree.

**WP 6.2 Cutover** *(needs permission for each change)*
* The units, disabling the legacy unit, and a tested rollback.

```
0.1 ─┬────────────────────────────────────────────┐
     └─► 1.1 ─► 1.2 ─┬─► 2.1 ───────────────────┐  │
0.2 ────────────────┼─► 2.2 ───────────────────┼─►4.1 ─► 4.2 ─► 5.1 ─► 6.1 ─► 6.2
                    ├─► 2.3 ─┐                 │
                    └─► 2.4 ─┴─► 3.1 ──────────┘
```

---

## 10. Open decisions
| # | Decision | Recommendation / status |
|---|---|---|
| D1 | Process topology: a supervisor binary, or systemd template units (`chibio-reactor@.service`)? | A supervisor binary, which means fewer units needing permission. It also owns clock trust. |
| D2 | While waiting for time confirmation, which loops keep running? | **Default per your instruction: none.** Recommendation: allow loops with `needs_wall_clock() == false` (thermostat, stirring) to resume at once. |
| D3 | IPC | JSON over Unix sockets (§5.1). |
| D4 | On a normal stop, switch everything off? | Yes. The watchdog trips anyway when the HAL exits. |
| D5 | Auto-resume after a reactor `Faulted` → Ready? | Yes, with a gap note in the events log. |
| D6 | Static musl binary, or glibc 2.28? | musl static. |
| D7 | Paths for data, state and sockets | `/root/chibio/{data,state}` (gitignored), `/tmp/chibio` during development, `/run/chibio` in production (needs permission). |
| D8 | Diverge from upstream `HarrisonSteel/ChiBio` | Accept. |
| D9 | Hardware watchdog facts: the timeout, and what loses power | Need you or the schematics to confirm. The design assumes ≤ 1 s and a full reset of the reactors. |
| D10 | Legacy hotfixes (phase 0b) | Only if real experiments are planned before cutover. |
| D11 | Port C1–C6 | Port them as `CycleModule`s. |
| D12 | CSV changes | Keep the columns identical. Put events in a separate log. |
| D13 | Language | **Rust (tentative).** Python only for offline tooling. |
| D14 | Apply the confirmed time as an app-level offset, or set the system clock? | An app-level offset: no permission needed, and no conflict with timesyncd. |
| D15 | Manual output commands while a loop holds that resource | Reject with "controlled by X". |

---

## 11. Risks
| Risk | Mitigation |
|---|---|
| The watchdog toggling is late because of CPU stalls | A dedicated thread, at most real-time-ish priority (needs permission?), measured in WP 6.1. |
| The HAL is still a single point of failure | Keep it small, test it heavily with fault injection, restart it from the supervisor, and rely on `boot_epoch` recovery and persisted state. |
| Problems with the armv7 musl cross-toolchain | WP 0.1 proves the toolchain end to end before anything else is built. |
| Golden traces are timing-dependent | Record them with no faults; test retry paths separately. |
| The persisted state is corrupted | Atomic writes, `.bak`, a schema version, and `device_id` binding. |
| The clock is wrong after boot | The clock trust gate with user confirmation (§5.5). Monotonic time for intervals. |
| The turbidostat behaviour drifts | Characterisation vectors, and a side-by-side simulated comparison before cutover. |
| Agents diverge from the contracts | Phase 1 is a review gate. Traits are compiled and shared. CI runs `cargo test`, `clippy` and the fixtures. |
