# Chi.Bio OS — Architecture

This document describes how the Chi.Bio control software is built today (as of
commit `c4e6950`). It is the starting point for a refactor aimed at stability.
It pays particular attention to two things: how threads are used, and why a
fault on **one** reactor can end the experiments running on **all eight**.

Line numbers refer to `app.py` at that commit.

---

## 1. System overview

Chi.Bio is an automated bioreactor platform. One **control computer** (a
BeagleBone Black) drives up to **eight reactors** (`M0`–`M7`). Each reactor
has a pump board attached. Users work through a web UI served by the control
computer.

```
 Browser (index.html + HTMLScripts.js, polls every 2 s)
        │  HTTP (Flask, served by gunicorn on 192.168.7.2:5000)
        ▼
 ┌──────────────────────── app.py (single process) ───────────────────────┐
 │  Flask routes ── global dicts sysData / sysDevices / sysItems ──┐      │
 │  Background threads (watchdog, experiment, thermostat, pumps…)  │      │
 │                       │                                         │      │
 │                 I2CCom()  ── one global threading.Lock ─────────┘      │
 └───────────────────────┼────────────────────────────────────────────────┘
                         ▼
        I2C bus 2 ── TCA9548A-style multiplexer @0x74 ── channel per reactor
                                                     │
            ┌────────────────────────────────────────┴───────────┐
            │ per reactor (identical addresses on every channel): │
            │   0x18 MCP9808 thermometer (internal / board)        │
            │   0x5a MLX90614 IR thermometer (media), via SMBus     │
            │   0x39 AS7341 11-channel spectrometer                 │
            │   0x48 DAC (laser 650 nm drive)                       │
            │   0x60 PCA9685 PWM: LEDs, UV, stirrer, heater        │
            │   0x61 PCA9685 PWM on pump board: pumps 1–4 (H-bridge)│
            └──────────────────────────────────────────────────────┘

 On the control board, the same for all reactors: 0x1b MCP9808 thermometer ("external")
 GPIO: P8_11 hardware watchdog · P8_15 multiplexer RESET · P8_17 D-latch
```

All reactors use the **same I2C addresses**, so only one reactor can be on the
bus at a time. The multiplexer selects which one.

### Repository contents

| File | Role |
|---|---|
| `app.py` (~2300 lines) | All backend logic: hardware drivers, control loops, data logging, HTTP API. |
| `templates/index.html` (~2700 lines) | Jinja template for the single-page UI. Each button posts inline jQuery `$.ajax` to an endpoint. |
| `static/HTMLScripts.js` | `getSysData()` polls `/getSysdata/` every 2 s. `updateData()` redraws indicators and Google Charts. |
| `cb.sh` | Launcher: `gunicorn -b 192.168.7.2:5000 app:application`. This uses gunicorn's defaults: 1 sync worker, 30 s timeout. |
| `setup.sh` | One-shot provisioning script for the BeagleBone. It enables root SSH with password `root`, installs dependencies and builds the vendored `Adafruit_BBIO`. |
| `Adafruit_BBIO-1.2.0.tar.gz` | Vendored GPIO library. |

There are no tests, no package structure and no configuration file. Hardware
access cannot be faked, so the code cannot be run off-target.

---

## 2. State model

All state lives in three module-level dicts. Any thread can mutate them, and
**none of them is protected by a lock**.

* **`sysData[M]`** (l.31–110): one deep-copied dict per reactor. It mixes four
  kinds of data:
  * **Configuration**: targets, defaults, min/max, calibration constants, the
    LED version.
  * **Runtime flags**: every actuator's `ON`, `Experiment.ON`, `present`.
  * **Measurements**: `current` values, plus `record` lists of the time series
    plotted in the UI.
  * **UI-only data**: `Terminal.text`, which is an HTML string that is
    prepended to, and `UIDevice`.

  The whole dict is sent to the browser by `jsonify`. It is also dumped to
  `<start>_<M>.txt` every 10 cycles.
* **`sysDevices[M]`** (l.90–110): per-reactor driver objects. These are the
  `Adafruit_GPIO.I2C` device handles and the `smbus2.SMBus` handle. The dict
  also holds `startup` flags for the PWM chips and the bookkeeping for the
  thread "generations" (`threadCount`, `active`, `thread`).
* **`sysItems`** (l.114–171): global constants and global state. It holds the
  PWM register maps, the AS7341 SMUX map, the multiplexer handle and channel
  masks, the watchdog state, and **`UIDevice`**, which is the reactor currently
  selected in the UI.

Device presence is a single integer, `sysData[M]['present']`. It is set by
probing the internal thermometer (`scanDevices`, l.523). It is cleared as a
side effect inside `I2CCom` (l.1514, l.1519).

---

## 3. Startup sequence

`app.py` does hardware work **at import time**:

1. **l.196–204**: configure the GPIOs and **start the watchdog thread**.
2. **l.2309–2313**: `initialiseAll()` runs at import, under both gunicorn and
   `__main__`:
   * It creates the multiplexer handle and sleeps 2 s.
   * It calls `initialise(M)` for all 8 slots. For each slot, `initialise`
     resets `sysData[M]`, creates the I2C handles, and probes the device with
     `scanDevices(M)`. If the device is present, `initialise` turns everything
     off. It then detects the LED board version (V1/V2) by flashing LEDH and
     LEDG and reading the spectrometer.
   * It calls `scanDevices("all")` again.

`initialise(M)` is also the handler behind **`/ExperimentReset`**. That means
the full hardware re-initialisation, including LED flashing and
re-creating the I2C handles, can be run on a reactor **while its threads are
still running**.

Because initialisation happens at import time, every process that imports
`app.py` drives the hardware. If gunicorn ever ran more than one worker, or
restarted a worker, the hardware would be re-initialised and all state would
be lost. See §6.4.

---

## 4. HTTP API

Most routes do synchronous I2C work inside the request thread.

| Route | Purpose | Notes |
|---|---|---|
| `GET /` , `GET /getSysdata/` | Render or serialise `sysData[UIDevice]`. | Polled every 2 s. Mutates `presentDevices` in place. |
| `POST /changeDevice/<M>` | Set the global `UIDevice`. | Global, not per-browser. |
| `POST /scanDevices/<which>` | Re-probe presence. | Sets `present=1` before it probes. |
| `POST /SetOutputTarget/<item>/<M>/<value>` | Clamp and set a target, and restart the output if it is on. | |
| `POST /SetOutputOn/<item>/<force>/<M>` | On, off or toggle an output, via `SetOutput()`. | Starting `Stir` blocks for up to 3 s. Starts pump and thermostat threads. |
| `POST /Direction/<item>/<M>` | Reverse a pump. | |
| `POST /MeasureOD`, `/MeasureFP`, `/MeasureTemp/<which>`, `/GetSpectrum/<gain>` | Manual measurements. | ~1–2 s each. They can interleave with the experiment thread on the same chip. |
| `POST /CalibrateOD/...` | Compute `OD0`. | |
| `POST /SetFPMeasurement/...`, `/SetCustom/...`, `/SetLightActuation/...` | Configure features. | Always act on `UIDevice`, with no `M` parameter. |
| `POST /CharacteriseDevice/<M>/<Program>` | Sweep LEDs and spectrometer in a thread. | Uses `args=(M)`, which is not a tuple (l.1355). It only works because `M` is the 1-character string `"0"`. |
| `POST /Experiment/<value>/<M>` | Start or stop the automated experiment. | |
| `POST /ExperimentReset` | `initialise(UIDevice)`. | See §3. |

The UI always sends `M = "0"`. The server resolves `"0"` to
`sysItems['UIDevice']` **when the request arrives**. If two browser tabs or two
users are connected and one of them switches reactors, the other one's clicks
go to the wrong reactor.

---

## 5. Threads and control loops

### 5.1 Inventory

There are no long-lived worker loops. Every periodic activity is a **chain of
short-lived daemon threads**: each iteration ends by spawning a new `Thread`
that runs the same function again.

| Activity | Function | Period | Spawned by | How it stops |
|---|---|---|---|---|
| Hardware watchdog | `runWatchdog` (l.176) | ~0.2 s | itself | `sysItems['Watchdog']['ON']=0` |
| Experiment cycle (one per reactor) | `runExperiment` (l.2152) | `cycleTime` = 60 s | `/Experiment`, itself | `Experiment.ON==0` or a generation mismatch |
| Thermostat (one per reactor) | `Thermostat` (l.839) | 30 s | `SetOutput('Thermostat')`, itself | `ON==0` or a generation mismatch |
| Pump PWM (4 per reactor) | `PumpModulation` (l.766) | ~63 s | `SetOutput('PumpN')`, itself | `ON==0` or a generation mismatch |
| Custom program | `CustomProgram` (l.1138) | once per cycle | `runExperiment` | runs once |
| Custom LED pulse | `CustomLEDCycle` (l.1304) | ≤30 s | `CustomProgram` C1 | runs once |
| Characterisation | `CharacteriseDevice2` (l.1363) | minutes | HTTP | runs once |
| HTTP requests | Flask views | — | gunicorn worker | — |

At steady state with 8 active reactors there are roughly 1 watchdog, 8
experiment, 8 thermostat and 16 pump threads alive. There are often also stale
pump and thermostat threads from earlier "generations" that are still
sleeping. The watchdog alone creates about 430,000 threads per day.

### 5.2 How one experiment cycle works

Each cycle runs in `runExperiment`, l.2152–2304:

1. Turn the stirrer off and wait 5 s for the liquid to settle.
2. Run `MeasureOD` four times (laser on, AS7341 read, laser off) and average.
3. Run `MeasureTemp` for the internal, external and IR thermometers, then
   `MeasureFP` for each enabled fluorescent protein.
4. Call `RegulateOD`, which runs the turbidostat or chemostat controller (and
   optionally `Zigzag`). It writes the Pump1 and Pump2 targets, and then
   `SetOutputOn(Pump1/2, 1)` spawns new pump-modulation threads.
5. Apply light actuation. If a custom program is enabled, spawn
   `CustomProgram`.
6. Sleep for the Pump2 on-time, then restart stirring.
7. Append to the `record` lists, downsample when there are more than 200
   points, and append a row to `<start>_<M>_data.csv`. Every 10 cycles, dump
   `sysData[M]` as JSON.
8. Sleep for the rest of the cycle. If the experiment is still on **and** the
   generation matches, spawn the next `runExperiment`. Otherwise call
   `turnEverythingOff`.

The thermostat runs independently. It reads the IR temperature every 30 s, runs
a PI+MPC controller, and sets the heater PWM. The pumps do slow PWM: they
switch on for `|target| × cycleTime` within each ~63 s window.

### 5.3 Synchronisation primitives

There is exactly **one** lock: the global `lock` (l.26). It is acquired in two
places:

* **`I2CCom`** (l.1435–1535), for the duration of one register read or write.
  This covers selecting the multiplexer channel, the transfer, and
  deselecting the channel. It is acquired and released manually, without
  `with`.
* **`csvData`** (l.1870–1883), around writing the CSV file. This is meant to
  avoid I/O lag during I2C transfers. It is also acquired manually.

Everything else is coordinated through unsynchronised shared flags:

* **Generation counters** (`threadCount`, modulo 100). A new thread increments
  the counter, and an older thread checks `counter == mine` before acting. The
  increment is a read-modify-write with no lock, and the check and the action
  that follows it are not atomic.
* **`active` busy-wait flag** in `PumpModulation` (l.775). This is a spin-wait
  on a plain integer, not a mutex.
* **`ON` flags** that HTTP handlers and threads both read and write.

---

## 6. Threading problems

The issues are ordered roughly by impact.

### 6.1 The global I2C lock can be leaked → every reactor freezes

`lock.acquire()` and `lock.release()` are not in `try/finally`. Any exception
raised between them leaves the lock held forever:

* **`csvData`** (l.1870): `open()` or `writerow()` raises, for example when the
  disk is full, permissions are wrong, or the path is invalid. The lock is
  never released.
* **`I2CCom`**: the recovery code in the `except` branch (l.1460–1466) calls
  `toggleWatchdog()` and `GPIO.output(...)` **outside** any `try`. If either of
  them raises, the lock is leaked.

When the lock leaks, every thread for every reactor blocks at its next I2C
call. The watchdog thread does not use the lock, so it keeps running. The
hardware therefore **stays powered with every output frozen in its last
state**. That can mean heaters at full power, pumps running or LEDs on, with
no control loop running. This is arguably worse than a crash. The process looks
alive, and the UI keeps polling `getSysdata` (which does not touch I2C), so it
shows stale values.

### 6.2 Multi-transaction protocols are not atomic per chip

The lock only covers a single register access. Higher-level operations consist
of many accesses with sleeps in between:

* An **AS7341 measurement** (`AS7341Read`) is about 40 register accesses plus a
  sleep of up to 0.9 s.
* A **PWM update** (`setPWM`) writes ONL/ONH/OFFL/OFFH and then reads them back.

Nothing stops two threads from running these sequences on the **same
reactor** at the same time. Examples:

* The experiment thread's `MeasureOD`, the UI's `/MeasureOD` or
  `/GetSpectrum`, and `CharacteriseDevice2` can interleave SMUX and bank
  configuration on the same spectrometer. The result is corrupted readings or
  I2C errors.
* `CustomLEDCycle`, `LightActuation` and UI LED toggles can switch LEDs **during
  an OD or FP measurement**, which contaminates it.
* Two writers on the same PWM channel make the read-back verification in
  `setPWM` fail. After 10 consecutive mismatches this leads to `os._exit`
  (§7).

Interleaving accesses for *different* reactors is safe, because `I2CCom`
re-selects the multiplexer channel on every call.

### 6.3 Generation counters race, and stale threads keep acting

* Stopping and restarting an experiment **within one cycle** leaves two
  `runExperiment` threads alive. The old one sees `Experiment.ON == 1` again and
  continues its cycle: it measures, regulates, logs to the CSV and increments
  `cycles`. So two cycles run interleaved. At the end, its generation check
  fails and it takes the `else` branch (l.2302–2304), which calls
  **`turnEverythingOff(M)`**. That turns off the pumps, stirrer, heater and the
  **thermostat** of the *new* experiment, which then runs with no temperature
  control.
* `PumpModulation` checks `currentThread == threadCount` and *then* performs
  several I2C writes. A newer thread can start in between, so an old thread
  can switch a pump on after the new thread has switched it off.
* The `active` spin flag (l.775) is a check-then-set race. It does not provide
  mutual exclusion.
* `threadCount` wraps modulo 100. This is harmless in practice, but the
  counters are shared, unprotected integers.

### 6.4 The gunicorn worker model and process lifetime

* gunicorn runs the app in a **sync worker with a 30 s timeout**. A request
  that blocks for longer than that gets the worker **killed**, which takes all
  the experiment threads and the watchdog with it. gunicorn then starts a new
  worker, which re-imports `app.py`, runs `initialiseAll()`, and resets all
  state. The code already works around this for characterisation (l.1352), but
  every route that does I2C work is exposed in principle: they all wait on the
  global lock and on retry loops with sleeps.
* Hardware initialisation runs at import time, so `--workers N` with N > 1, or
  `--preload` combined with forking, would make several processes each toggle
  the watchdog and drive the same bus.
* Experiment state exists **only in memory**. Any process exit, for any reason,
  loses all experiment state on all reactors. The CSV and JSON files are
  written, but nothing reads them back to resume.

### 6.5 Background thread exceptions fail silently

If a background thread raises an unhandled exception, the thread dies and a
traceback goes to stderr. Because each loop is a chain of threads, **the loop
ends** and nothing notices:

* **Experiment chain dies.** Examples: an `IndexError` in `RegulateOD` on
  `Pump1.record[pv]` (l.2043), a `ValueError` in `MeasureTemp` when a failed
  internal thermometer read returns 0 and `int('', 2)` is evaluated (l.1740–1742),
  JSON serialisation errors, or file errors.

  When this happens, the UI still shows "running". The pump chains keep
  cycling at their **last duty cycle with no OD feedback**. Nothing is logged
  to the CSV any more.
* **Thermostat chain dies.** The heater PWM stays at whatever value was last
  written, which can be 100%. Nothing turns it off.
* **Watchdog chain dies.** This happens if `Thread.start()` fails, for example
  with `RuntimeError: can't start new thread` under resource pressure, or if
  `GPIO.output` raises. The hardware watchdog then cuts power to **all**
  reactors.

### 6.6 Unsynchronised shared state

`sysData` is read by `jsonify` and `simplejson.dump` while other threads append
to its `record` lists and replace them (`downsample`). In CPython, single dict
and list operations are atomic under the GIL, and the key sets are fixed after
initialisation, so this rarely crashes. However:

* Values within a snapshot can be mutually inconsistent.
* `runExperiment` temporarily sets `startTimeRaw = 0` (l.2269) to make the dict
  serialisable.
* `/ExperimentReset` replaces the I2C handles and clears the `record` lists
  underneath running threads.

### 6.7 The watchdog only checks that the process is alive

`runWatchdog` toggles P8_11 unconditionally while `Watchdog.ON == 1`. It
proves the Python process is scheduling threads. It does **not** prove that any
control loop or the I2C bus is healthy (see §6.1). The only way the software
uses the watchdog to stop the hardware is a **global** kill. This has a
per-reactor consequence, described in §7.

---

## 7. Failure isolation: one reactor can kill all eight

The central stability problem: the software has **no notion of a per-reactor
fault**. Error handling escalates straight to terminating the process:

```python
sysItems['Watchdog']['ON']=0   # stop kicking the hardware watchdog → power off ALL reactors
os._exit(4)                    # kill the process → lose ALL in-memory experiment state
```

### 7.1 Paths that bring the whole system down

| Location | Trigger | Scope of the real fault |
|---|---|---|
| `I2CCom` l.1426–1431 | Any I2C call to a reactor whose `present == 0` | That reactor |
| `I2CCom` l.1468–1473 | The multiplexer fails to switch or confirm 20 times | Possibly the bus, possibly one reactor's channel |
| `I2CCom` l.1516–1522 | 10 consecutive failed transfers to any chip except the AS7341 and the internal thermometer | One chip on one reactor |
| `setPWM` l.1797–1800 | PWM read-back mismatches 10 times in a row | One chip on one reactor, or the write race in §6.2 |

### 7.2 Concrete cascades

* **A flaky thermometer.** `MeasureTemp(M,'Internal')` fails 3 times. `I2CCom`
  sets `present = 0` (l.1512–1515) and returns 0. The **very next** I2C call
  for that reactor hits the "absent device" check: `MeasureTemp(M,'External')`
  in the same cycle, or the thermostat, or a pump thread. That check calls
  `os._exit(4)`, and all 8 experiments are lost.
* **A reactor or pump board unplugged, or a loose ribbon cable** during a run.
  The PWM, DAC or IR thermometer transfers fail 10 times, the process exits,
  and all 8 experiments are lost.
* **The UI "Scan devices" button** during a run. A transient probe failure on a
  running reactor sets `present = 0`. That reactor's own threads then trigger
  the absent-device exit.
* **Concurrent writes to the same LED or PWM channel** (§6.2). The
  verification mismatch counts towards the 10 failures that end in exit.

### 7.3 Effects of a process exit

1. The watchdog stops, and the hardware powers down every reactor's heaters,
   stirrers, LEDs and pumps.
2. All in-memory state is lost: targets, controller integrators, calibration
   (`OD0`), cycle counts and plotted history. The CSV files on disk survive.
3. If gunicorn restarts the worker, `initialiseAll()` re-detects the hardware
   with everything off. **No experiment resumes.** A user has to notice,
   recalibrate and restart each reactor by hand.

### 7.4 Missing per-reactor safety

There is no per-reactor safe state that the software can fall back to. The
watchdog cuts power to all reactors at once. There is no code path that says
"reactor M3 has failed: switch M3's heater and pumps off, mark it FAULTED,
alert the user, and keep M0–M2 and M4–M7 running". The software also treats
an I2C failure during measurement differently depending on the chip:

* AS7341 failures are absorbed, and the reading falls back to unity or zero
  values (l.1086–1094).
* Internal thermometer failures mark the reactor absent.
* Failures on any other chip end the process.

---

## 8. Other notable issues

These are not threading problems, but they are relevant to stability.

* **Python 3 bug in custom programs.** `CustomProgram` opens the parameter CSV
  in `'rb'` mode with `csv.reader` (l.1147). That fails on Python 3, so the
  custom-program thread dies on its first run.
* **Fragile parsing.** `MeasureTemp` decodes the thermometer by slicing
  `bin(x)[6:]` (l.1740). This assumes a fixed bit length, and an empty read
  raises an exception.
* **Unvalidated input.** URL parameters are cast with `float()` or `int()` and
  used as dict keys without validation. A NaN target passes the min/max clamp,
  and `time.sleep(NaN)` then kills the pump thread.
* **Hard-coded per-reactor constants.** The LEDF and LEDA OD calibration
  constants (`CF`) only exist for M0–M3. They are unused, but the code that
  sets them is dead and misleading.
* **Non-atomic file writes.** The JSON config dump opens the file with `'w'`,
  so a crash mid-write corrupts it. All output paths are relative to the
  working directory.
* **Insecure provisioning.** `setup.sh` enables root SSH with the password
  `root`. Every POST endpoint is unauthenticated, and the UI loads jQuery and
  Google Charts from CDNs, so the device needs internet access for the UI to
  work.
* **Monolith with no hardware abstraction.** Drivers, control algorithms, I/O
  and the web layer are interleaved in one file. Nothing can be unit-tested
  without a BeagleBone and a full set of reactors.

---

## 9. Implications for the refactor

These are directions suggested by the analysis above, not decisions.

1. **Per-reactor fault domain.** Replace every `os._exit` and every global
   watchdog kill with a per-reactor fault state:
   * Try a best-effort safe-off for that reactor (heater, pumps, LEDs and UV
     off).
   * Stop that reactor's loops and report the fault in the UI and the log.
   * Keep the other reactors running.

   Reserve the global watchdog kill for faults that really are global, such as
   the bus or multiplexer being unrecoverable.
2. **A bus manager that owns I2C.** Have one thread or component own the bus
   and serialise access to it. Use `with lock` or a request queue, so the lock
   can never leak. Make per-chip operations atomic per reactor: a whole AS7341
   measurement or PWM update runs as one job. Keep the lock fine-grained
   across reactors so a slow reactor cannot starve the others.
3. **One long-lived supervisor per reactor.** Replace the recursive thread
   chains with one loop per reactor, running its experiment, thermostat and
   pump scheduling as a single state machine. Wrap each iteration in an
   exception boundary that logs the error, applies safe-off, and either
   retries or marks the reactor FAULTED. Stop and restart then become
   explicit state transitions instead of generation counters.
4. **Separate control from the web server.** Run the control daemon as its own
   long-lived process. Talk to the web UI over a narrow IPC or API. Then
   gunicorn timeouts, worker restarts or UI bugs cannot touch the experiments.
   (In the new stack the web service may additionally open the experiment
   databases read-only for history queries: docs/design.md, "Readers".)
5. **Persist state and resume.** Checkpoint each reactor's configuration and
   controller state atomically (write to a temporary file, then rename), so
   that experiments resume after a process restart.
6. **Make the watchdog reflect liveness.** Kick the hardware watchdog from a
   supervisor that checks the bus manager is making progress, rather than from
   an unconditional timer.
7. **Explicit addressing.** Every API call should name its reactor. Drop the
   global `UIDevice` from the server.
8. **A hardware abstraction layer** with a simulated backend, so that control
   logic, fault handling and threading can be tested off-target.
