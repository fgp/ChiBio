# Chi.Bio OS — notes for agents

This branch family (`rust`, `rust/*`) implements the refactor described in
[docs/REFACTORING.md](docs/REFACTORING.md). The current system is described in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Read both before you start a
work package.

## ⚠️ HEATER SAFETY — READ THIS FIRST ⚠️
**Be very careful with the heater. A mistake can burn out the heating
element.**
- **Never switch the heater on for more than 1 second** until you have proven
  that temperature regulation works. Before any longer heating, check that:
  - the temperature sensors (IR, internal, external) give plausible values;
  - those values respond to heating;
  - the control loop actually reduces the heater output as the temperature
    approaches the target.
- **The target temperature must never exceed 35 °C** for now. Enforce this in
  code, as a hard limit, not just in the configuration.
- **Every test that heats must have its own hard cut-off,** independent of the
  regulation under test:
  - switch the heater off if the IR temperature goes above 36 °C;
  - switch it off if a temperature reading is missing, stale or implausible;
  - switch it off when the test ends, errors or is interrupted.

  Always set the heater with a short TTL, so the HAL switches it off by itself
  if your code dies.
- **Start with low duty cycles.** Watch the temperature throughout, and never
  leave the heater running unattended or after a test finishes.
- **If anything looks wrong,** switch the heater off at once, then tell the
  user.

## Branching
- `rust` is the integration branch. Do each work package on its own branch
  created from `rust` (e.g. `rust/wp-2.1-rpc`), in its own worktree.
- Merge back into `rust` only when the package's "Done" criteria from
  REFACTORING.md §9 are met and its tests pass.
- Changes to the Phase 1 contracts (shared types and traits) need the user's
  sign-off.
- `master` holds the legacy Python code that runs on the device. Don't change
  it.

## The device (real lab hardware — read carefully)
- **Access:** `ssh chibio` logs in as root on the BeagleBone Black (Debian 10,
  armv7, 1 core, 483 MB RAM, no swap).
- **What's there:**
  - `/root/chibio` is a git checkout of `master` (fgp/ChiBio). It runs the
    legacy software through the `chibio` systemd service.
  - Old data lives in `/root/chibio.old*`. **Never modify or delete it.**
- **Reactors:** only **one is connected, in slot M0** (device ID
  `49163623021729157794`). More may be connected later.

### What you may do without asking
- **Run test code on the device.** Put files under `/root/chibio`, e.g.
  binaries in `/root/chibio/bin/`, and use `/tmp` for scratch.
- **Control the `chibio` service.** Read its unit file, and run
  `systemctl stop|start|restart|status chibio`. Leave all other services
  alone.
  - **Stop `chibio` before any new code touches the I2C bus,** because two
    processes driving the multiplexer corrupt each other's transfers.
  - **Start it again afterwards.**
- **Actuation on M0:**
  - stirring may be turned on;
  - the heater may be turned on, **strictly following the HEATER SAFETY rules
    above** (≤ 1 s until regulation is proven, target ≤ 35 °C, a hard cut-off
    in every heating test);
  - pumps may run, but **only for a few seconds at a time.** The tubing isn't
    connected to anything.
- **Local machine:** install Rust tooling and crates as needed (`cargo install`,
  `rustup target add`, dependencies).

### What needs the user's explicit permission, every time
- Any change outside `/root/chibio` and `/tmp` on the device. That includes
  packages, systemd units, `/etc`, users, network settings, system-wide pip,
  and **setting the system clock**. Ask, and don't invent workarounds to avoid
  asking. Each approval covers only that one change.
- **Rebooting the device.** Only do it if it's unavoidable, because it may not
  come back. It takes about 1 minute until ssh works again.

## Cross-compiling for the device
- **Target:** `armv7-unknown-linux-musleabihf` (static binaries), built with
  `cargo zigbuild --release --target armv7-unknown-linux-musleabihf`.
- **PATH:** `~/.cargo/bin` (which holds `cargo-zigbuild`) may not be on PATH.
  Use `PATH=$HOME/.cargo/bin:$PATH`.
- **zig is installed as a snap, and its library directory is read-only.**
  cargo-zigbuild fails with "Read-only file system" unless `ZIG_LIB_DIR`
  points to a writable copy of `/snap/zig/<rev>/lib` (~185 MB).
- **Verified 2026-12-08:** a static armv7 binary with tarpc, tokio and Rhai
  runs on the device. A tarpc call over a Unix socket takes about 0.5 ms
  there.
