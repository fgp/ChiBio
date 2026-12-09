# Chi.Bio OS — Development guide

How to build, test and deploy the Rust stack described in
[REFACTORING.md](REFACTORING.md). Device rules (heater safety, actuator
envelope, permissions, hardware lock) are in the `deploy-and-run-on-device` skill
([.claude/skills/deploy-and-run-on-device/SKILL.md](../.claude/skills/deploy-and-run-on-device/SKILL.md), summarised in [`CLAUDE.md`](../CLAUDE.md)) and
take precedence over anything here.

## Layout

```
Cargo.toml              workspace; ALL third-party versions live in [workspace.dependencies]
Cargo.lock              committed
.cargo/config.toml      aliases `cargo xbuild` / `cargo xtest`, armv7 musl target settings
crates/
  chibio-api/           Phase 1 contracts: types, HAL traits, Backend traits, SafetyConfig,
                        ReactorControl / ControlService, data formats      (lib)
  chibio-clock/         Clock trait, SystemClock, VirtualClock (WP 2.3)    (lib)
  chibio-rpc/           tarpc services, socket paths, deadlines (WP 2.1)   (lib)
  chibio-hal-core/      backend-independent HAL logic (WP 2.2)             (lib)
  chibio-hal/           real backend + drivers; bin `chibio-hal`           (bin)
  chibio-sim/           simulator backend (WP 2.3)                         (lib)
  chibio-control/       store, adapters, Rhai runtime, persistence;        (lib + bin `chibio-reactor`)
  chibio-supervisor/    bin `chibio-supervisor` (WP 4.2)                   (bin)
  chibio-web/           bin `chibio-web` (WP 5.1)                          (bin)
  chibioctl/            bin `chibioctl` (WP 4.2)                           (bin)
deploy/                 build.sh, deploy.sh, device-test.sh, env.sh
docs/                   REFACTORING, ARCHITECTURE, RPC, STATE, SAFETY, SCRIPTING, DEVELOPMENT
tests/fixtures/         legacy golden I2C traces and characterisation vectors (WP 0.2)
app.py, templates/, static/   legacy code (untouched until cutover)
```

The plan's `chibio-types` and `chibio-hal-api` are merged into
`chibio-api` (REFACTORING.md §5.7).

## Toolchain

* Rust via rustup (stable; the workspace declares `rust-version = 1.85`, so
  the lock file resolves to crates that build with 1.85). Edition 2024.
* Cross-compiling: `rustup target add armv7-unknown-linux-musleabihf`,
  `cargo install cargo-zigbuild`, and zig (installed as a snap).
* `~/.cargo/bin` may not be on `PATH`; the deploy scripts add it.
* **zig's snap lib directory is read-only.** cargo-zigbuild needs
  `ZIG_LIB_DIR` pointing to a writable copy. The scripts use (and create if
  missing) the shared copy `~/.cache/chibio/zig-lib`
  (`cp -r /snap/zig/current/lib ~/.cache/chibio/zig-lib`).

## Building and testing on the host

```sh
cargo build
cargo test
cargo clippy --all-targets      # must be warning-free
cargo doc --no-deps             # the contracts are documented in rustdoc
```

Dependencies: add a new third-party crate only to `[workspace.dependencies]`
in the root `Cargo.toml` (in a separate small commit, mentioned in your
report), and refer to it from your crate with `foo = { workspace = true }`.
Every crate has `[lints] workspace = true`.

## Building for the device

```sh
deploy/build.sh                 # all binaries, release, armv7 static musl
deploy/build.sh -p chibioctl    # one package
```
Output: `target/armv7-unknown-linux-musleabihf/release/<bin>`. Release
profile: `opt-level = "s"`, thin LTO, `panic = "unwind"` (native script
functions' panics must be catchable).

## Deploying

```sh
deploy/deploy.sh                       # build, then copy to chibio:/root/chibio/dev/<branch>/bin/
deploy/deploy.sh --no-build
deploy/deploy.sh --dest /root/chibio/bin   # production location (cutover only, WP 6.2)
```
Environment overrides: `CHIBIO_HOST` (default `chibio`), `CHIBIO_DEVICE_DIR`
(default `/root/chibio/dev/<current branch>`). The script refuses
destinations outside `/root/chibio`.

## Running tests on the device

```sh
deploy/device-test.sh -p chibio-api                 # cross-build test binaries, copy, run
deploy/device-test.sh -p chibio-hal -- fake_bus     # pass a filter to the test binaries
CHIBIO_TEST_WRAP="flock -w 600 /tmp/chibio-hw.lock" deploy/device-test.sh -p chibio-hal -- --ignored
```
Test binaries go to `/root/chibio/dev/<branch>/tests/`. Pure tests
(FakeBus, serde, logic) need no lock. **Anything that touches I2C or GPIO
must hold the hardware lock** (`flock /tmp/chibio-hw.lock …`), needs the
legacy service stopped (`systemctl stop chibio`), and — because the reactors
are only powered while the watchdog GPIO toggles — must run with the HAL's
watchdog (or an equivalent toggler) active. Hardware tests should be
`#[ignore]`d by default so a plain `cargo test` never touches the bus.

Heating tests: see CLAUDE.md. They must check `HalHealth::safety.profile ==
Test` and refuse to run otherwise; the default `SafetyConfig` is the test
profile.

## Running the HAL server (`chibio-hal`)

```sh
# Anywhere (simulator on the system clock; no hardware, no lock):
cargo run -p chibio-hal -- --backend sim --socket-dir /tmp/chibio
cargo run -p chibio-hal --bin chibio-hal-client -- devices

# On the device (legacy service stopped; holds /tmp/chibio-hw.lock for its lifetime):
systemctl stop chibio
/root/chibio/dev/<branch>/bin/chibio-hal --backend real --socket-dir /tmp/chibio
```
Options: `--backend real|sim` (default `real`), `--config <hal.toml>` (a
`HalConfig`: `[safety]`, `[watchdog]`, …; **without it the test safety
profile is active**; an unreadable, unknown-key or invalid file makes the HAL
refuse to start), `--socket-dir` (else `$CHIBIO_SOCKET_DIR`, else
`/tmp/chibio`), `--log-level` / `RUST_LOG`. Sim only: `--sim-reactors
M0,M2` (optionally `M0=<device-id>`), `--sim-seed`, `--sim-initial-temp`,
`--sim-initial-od` (default 0), `--sim-nominal-latency`,
`--sim-watchdog-powers-reactors`. Logs go to stderr
(journald); the active safety profile is logged at start. The socket
`<dir>/hal.sock` appears only once the HAL is ready (watchdog running, boot
wait done, initial scan done).

* **Start-up (real):** refuses if `app.py`/gunicorn runs, if the hardware
  lock is held, or if a HAL already serves the socket. Exit code 1 for every
  start-up failure.
* **Shutdown:** SIGTERM/SIGINT → stop serving, all-off on every reactor, stop
  the watchdog (reactors lose power: the documented safe state), watchdog pin
  low, remove the socket, release the lock, exit 0. A second signal exits at
  once. A panic in a `hal-*` thread aborts the process (watchdog stops).
* **Sim:** the watchdog `boot_wait` is cut to 0.1 s unless
  `--sim-watchdog-powers-reactors` is given or the config sets it.

`chibio-hal-client` (a test client; the real CLI is `chibioctl`, WP 4.2):
`devices | health | scan | info M0 | temps M0 | spectrum M0 --light
LASER650=0.5 | set M0 LEDA=0.1 --hold 2 | set M0 HEAT=0.3 --ttl 1 --hold 3 |
pump M0 P1 forward 1.5 | all-off M0 | reprobe M2 | stress --secs 300 M0 M2`.
A device is a slot name or a device ID. The client itself enforces the
CLAUDE.md test limits (heater only with the test profile, ≤ 0.3 duty and
≤ 1 s TTL with an IR cut-off; stirrer, LEDs, laser ≤ 0.5; pumps ≤ 2 s; no UV).
`chibio-hal-diag emergency-off` checks `emergency_off` electrically (backend
directly, under the lock, with its own watchdog).

Tests: `cargo test -p chibio-hal --test server_sim` starts the binary and the
in-process server on the simulator.

## Running the full stack (`chibio-supervisor`, `chibioctl`)

The supervisor is the main process (REFACTORING.md §5.3): it spawns
`chibio-hal` and one `chibio-reactor --device <id>` per present device, from
`--bin-dir` (default: its own directory), and serves `ControlService` on
`<socket-dir>/control.sock`.

```sh
# Anywhere (simulator; no hardware, no lock). Sockets must be short paths.
cargo build --bins
target/debug/chibio-supervisor --backend sim --sim-reactors M0,M2 \
    --socket-dir /tmp/chibio --data-dir /tmp/chibio-data --script-dir scripts
# On the device (legacy service stopped; the HAL it spawns takes the lock):
D=/root/chibio/dev/<branch>
$D/bin/chibio-supervisor --backend real --socket-dir /tmp/chibio \
    --data-dir $D/data --script-dir $D/scripts
```
Options: `--backend real|sim`, `--hal-config <hal.toml>` (without it: the
test safety profile), `--socket-dir`, `--data-dir` (env `CHIBIO_DATA_DIR`),
`--bin-dir`, `--script-dir` (passed to the reactors; default
`<data-dir>/scripts`), `--ntp-flag` (default
`/run/systemd/timesync/synchronized`), `--no-timedatectl`,
`--no-set-system-clock` (tests without `CAP_SYS_TIME`), `--rescan-interval`
(60 s), `--ping-interval` (5 s), `--max-poll-failures` (6),
`--hal-ready-timeout` (120 s), `--max-backoff` (60 s), and the sim options of
`chibio-hal` (`--sim-reactors`, `--sim-seed`, `--sim-initial-temp`,
`--sim-initial-od`, `--sim-nominal-latency`, `--sim-watchdog-powers-reactors`).

**Simulated vials start blank** (OD 0, medium only; logistic growth from 0
stays 0), as a real vial does when the zero is calibrated. The workflow on
the simulator is the one of the device: run `thermostat` + `od_calibration`
(settles a few minutes after the thermostat reports `thermalized`; about
25 min from a cold start in all), then **inoculate**, then activate the cycle:

```sh
chibioctl sim inoculate M0 0.1     # true OD of the simulated vial (0 to 10)
```
This calls `HalAdmin::sim_set_od` on the HAL, which only the simulator
backend implements (the real backend, and so a real HAL, answers
`InvalidArgument`: it is not possible against hardware). From Rust:
`HalClient::sim_set_od(&device_id, od)`, in-process tests
`SimBackend::set_od(slot, od)`. For a growing culture from the start (tests,
demos) use `--sim-initial-od 0.05` (`ReactorConfig::initial_od`).

* **Children** run in their own process group (Ctrl-C reaches only the
  supervisor, which stops them in order) with inherited stdout/stderr.
  Exited children are respawned with back-off (1, 2, 4 … 60 s; reset after
  60 s of uptime); a reactor's leases are force-released first. A child that
  fails `max-poll-failures` polls in a row is killed and respawned. A HAL
  restart leaves the reactor processes running (they pause and re-apply their
  outputs).
* **Adoption:** if the supervisor dies, its children keep running. A new
  supervisor finds them by their sockets (`SO_PEERCRED` for the HAL, `ping`
  for reactors) and adopts them instead of spawning new ones; it watches
  adopted processes through `/proc/<pid>/stat`. For the systemd unit
  (WP 6.2) this means `KillMode=process` (the supervisor stops its children
  itself on SIGTERM).
* **SIGTERM/SIGINT:** reactors get SIGTERM (final checkpoint, runs resume
  later; 45 s, then SIGKILL), then the HAL (all-off, watchdog stop; 30 s),
  then the control socket is removed; exit 0.
* **Experiments:** `create_experiment` needs a trusted clock (or
  `confirm_time` in the request) and tells every reactor (`join_experiment`);
  `end_experiment` calls `leave_experiment` on every reactor, marks the
  experiment ended in its database, truncates the WAL and removes the
  pointer. Every 60 s the supervisor runs the durability tick
  (`wal_checkpoint`) on the current experiment's database (STATE.md §2). A reactor process whose experiment differs from the current one is
  told to join/leave by the supervisor's poll (reconciliation).
* **Clock trust** (`time_status`, polled by the reactors every 2 s):
  `Synced` from the NTP flag file or `timedatectl show -p NTPSynchronized`,
  unless the wall clock is before the newest checkpoint; `confirm_time` sets
  the system clock (`clock_settime`) only while `Unconfirmed` and is kept in
  `state/time_confirmation.json` for the rest of the boot (kernel boot ID).
  Once trusted, the state stays trusted; wall-clock steps are logged, and an
  NTP correction after a user confirmation is logged as `clock_discrepancy`.

`chibioctl` (any machine with access to the socket directory; `--socket-dir`,
`--json`):

```
chibioctl status | reactors | health | rescan
chibioctl time status | time confirm <epoch-ms|YYYY-MM-DDTHH:MM:SSZ>
chibioctl experiment create <name> [--confirm-time T] | current | list | end
chibioctl experiment name <dev> <name> | name <dev> --clear
chibioctl reactor <dev> status | vars [--all] [--prefix P] | set <var> <value> [--hold] [--session ID] | release <session> <res>
chibioctl reactor <dev> join [--std] [--script NAME=lib:std/x.rhai|NAME=file.rhai]... [--config run.json]
chibioctl reactor <dev> activate <script> | deactivate <script> | all-off
chibioctl reactor <dev> records [--after N] [--limit N] [--tail] [--follow] [--newest] [--before SEQ] [--kind K]... [--event E]... [--source S]... | history
chibioctl reactor <dev> script-state <script> | measure temps|od [N] | restart
chibioctl checkpoint <dev> [--experiment F] [--data-dir ROOT]
chibioctl export [--experiment F] [--device D]... [--include-unresolved] [--data-dir ROOT (offline)]
chibioctl hal devices | health | scan | info <dev> | temps <dev> | reprobe <slot> | all-off <dev>
chibioctl hal reset-fault <dev> | reset-heater-lock <dev>
chibioctl script test <file.rhai> --sim 30m [--with-std] [--lib std/light.rhai] [--init VAR=VALUE] [--temp 25]
```
`<dev>` is a slot (`M0`), a device ID or a readable name. `chibioctl`
enforces the CLAUDE.md test limits itself: no direct heater, pump or UV
writes; stirrer/LED/laser ≤ 0.5; temperature set-points ≤ 35 °C and only
with the HAL's test profile; activating a script that owns the heater needs
every temperature set-point ≤ 35 (set it first with `reactor set`). `--no-test-limits` is refused unless the
HAL runs the production profile. `script test` runs the whole reactor
runtime on an in-process simulator and virtual clock (hours in seconds) and
exits 1 if a script failed or logged errors.

Example (standard run without pumping, thermostat at 30 °C):
```sh
chibioctl experiment create "trial 1"
chibioctl reactor M0 join --std
chibioctl reactor M0 set thermostat.target 30
chibioctl reactor M0 set cycle.mode off
chibioctl reactor M0 activate thermostat
chibioctl reactor M0 activate cycle
chibioctl reactor M0 records --tail --limit 20
chibioctl experiment end && chibioctl export
```

Tests: `cargo test -p chibio-supervisor --test full_stack` runs the real
binaries on the simulator (kill -9 of a reactor, the HAL and the supervisor;
clean restart; end and CSV export; clock trust and pointer repair).

## Inspecting experiment data

Each experiment is one SQLite database,
`<data-dir>/experiments/<folder>/experiment.sqlite` (STATE.md §3.2). It can
be read while the experiment runs, with any SQLite tool of **version 3.37
or newer** (the tables are `STRICT`; older versions refuse the schema as
malformed; Debian 10's Python has 3.27). Two rules:
* **Open it read-only** (`sqlite3 -readonly`, `?mode=ro` in a URI, or
  `sqlite3.connect("file:…?mode=ro", uri=True)` in Python). Only the
  supervisor and the reactor processes write; a manual write can break the
  invariants the reactors rely on (contiguous `seq`, one run configuration).
* **Keep transactions short** and close the connection when done. An open
  read transaction (an unfinished query, a notebook holding a cursor, a
  `BEGIN` without `COMMIT`) keeps the WAL from being reset, so
  `experiment.sqlite-wal` grows until it is closed.

```sh
sqlite3 -readonly experiments/<folder>/experiment.sqlite \
  "SELECT device_id, name, joined_at FROM devices;"
# Sample values with readable names and clock corrections applied:
sqlite3 -readonly -header -csv experiments/<folder>/experiment.sqlite \
  "SELECT * FROM samples WHERE variable = 'cycle.od' ORDER BY device_id, seq;" > od.csv
# Events:
sqlite3 -readonly experiments/<folder>/experiment.sqlite \
  "SELECT seq, t_wall, event, data FROM records WHERE event IS NOT NULL;"
```
```python
import sqlite3, pandas as pd
con = sqlite3.connect("file:experiment.sqlite?mode=ro", uri=True)
df = pd.read_sql("SELECT * FROM samples", con)
con.close()
```
The device has no `sqlite3` binary. A plain file copy of a database in use
can be inconsistent: copy it after the experiment ended (the WAL is then
empty and only `experiment.sqlite` matters), or use `chibioctl export` (CSV)
while it runs.

## Device directories

| Path | Use |
|---|---|
| `/root/chibio/dev/<branch>/bin/`, `…/tests/` | your binaries and test binaries |
| `/root/chibio/dev/<branch>/…` | experiments/state of your test runs (pass explicit paths) |
| `/tmp/chibio/` | development socket directory (`CHIBIO_SOCKET_DIR`) |
| `/tmp/chibio-hw.lock` | the hardware lock |
| `/root/chibio/bin/`, `/root/chibio/experiments/`, `/root/chibio/state/` | production (cutover) |

## Branching

* `rust` is the integration branch. Each work package is done on its own
  branch `rust-wp-<n>-<topic>` (a `rust/…` prefix is impossible while a
  branch called `rust` exists), in its own worktree, created from `rust`.
* Commit on your branch; don't merge into `rust` and don't push — the
  coordinator does that.
* Only touch your own crates. Changes to the shared contracts (`chibio-api`,
  `chibio-clock`'s `Clock` trait, docs/RPC.md, STATE.md, SAFETY.md,
  SCRIPTING.md) need the user's sign-off: describe them in your report
  instead of making them silently.
