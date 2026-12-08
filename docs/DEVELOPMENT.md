# Chi.Bio OS — Development guide

How to build, test and deploy the Rust stack described in
[REFACTORING.md](REFACTORING.md). Device rules (heater safety, actuator
envelope, permissions, hardware lock) are in [`CLAUDE.md`](../CLAUDE.md) and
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
`--sim-nominal-latency`, `--sim-watchdog-powers-reactors`. Logs go to stderr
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
