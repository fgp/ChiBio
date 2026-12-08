# Chi.Bio OS — notes for agents

This branch family (`rust`, `rust-wp-*`) implements the refactor described in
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
- **During the implementation, the target temperature must never exceed
  35 °C.** You work unsupervised and the device isn't monitored.
  - The production HAL allows setpoints of 0–50 °C, the legacy range, but that
    range must not be exercised now.
  - **Every test on the device must run the HAL with the safety test profile**
    (`safety.profile = "test"`: a 35 °C cap and a 36 °C cut-off;
    REFACTORING.md §5.2.3a).
  - Heating tests must check that the test profile is active and refuse to run
    otherwise.
  - Before the HAL's interlock exists, enforce ≤ 35 °C in the test code itself.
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

## ⚠️ ALL ACTUATORS: STAY WITHIN THE LEGACY RANGES ⚠️
**The hardware is not fool-proof. Over-driving it can destroy it.** Only use
values and sequences that the legacy software (`app.py` on `master`) uses. The
HAL enforces these in code (REFACTORING.md §5.2.3a).
- **Stirring:**
  - In tests, use the legacy default level **0.5**. Never exceed the legacy
    maximum of 1.0.
  - Always start the stirrer with the legacy spin-up: 1.0 for 1.5 s, then the
    target.
  - Don't run high levels for long, and don't switch it on and off rapidly.
- **PWM frequencies:** never change them from the legacy values. Reactor
  PCA9685 prescale `0x03` (≈1526 Hz); pump board `0x1e` (≈200 Hz).
- **Laser:** always apply the legacy DAC scaling `sf = 0.303`.
- **All PWM duties:** always within [0, 1]. Pumps ∈ [-1, 1], and only for a
  few seconds, because the tubing isn't connected.
- **Anything not covered here:** if you're unsure whether a value or sequence
  is safe, look at what the legacy code does. If it doesn't do it, ask the
  user first.

## Branching
- `rust` is the integration branch. Do each work package on its own branch
  created from `rust` (e.g. `rust-wp-2.1-rpc`), in its own worktree.
- Merge back into `rust` only when the package's "Done" criteria from
  REFACTORING.md §9 are met and its tests pass.
- Changes to the Phase 1 contracts (shared types and traits) need the user's
  sign-off.
- `master` holds the legacy Python code that runs on the device. Don't change
  it.

## Working as one of several parallel agents
- **Your branch.** Work only on your own feature branch (`rust-wp-<n>-<topic>`)
  in your own worktree. Commit there. **Don't merge into `rust` and don't
  push**; the coordinating session does that.
- **Your crates.** Only touch the crates and files your work package owns. If
  you need a change to a shared contract (`chibio-api`, docs/RPC.md,
  docs/STATE.md, docs/SAFETY.md, docs/SCRIPTING.md), don't make it silently.
  Describe it in your final report.
- **The device is shared.** Several agents may use it at the same time.
  - **Hardware lock.** Any code that touches the I2C bus or GPIO on the device
    must hold the lock:
    `flock /tmp/chibio-hw.lock <command>`, or `flock -w 600 …` to wait. Never
    access the hardware without it.
  - **Your own directory.** Put your files in
    `/root/chibio/dev/<your-branch>/`, which is inside the permitted
    `/root/chibio` and is not tracked by git. Use `/tmp` for throwaway files.
  - Don't change the tracked files of the `/root/chibio` checkout unless your
    work package says so.
  - Unit tests that don't touch hardware (e.g. cross-compiled `cargo test`
    binaries using `FakeBus`) may run without the lock.
- **The final report** to the coordinator lists: the branch, the commits, what
  is done, which tests ran and where (host or device), any deviations from
  the plan or contracts, and what is left open.

## The device (real lab hardware — read carefully)
- **Access:** `ssh chibio` logs in as root on the BeagleBone Black (Debian 10,
  armv7, 1 core, 483 MB RAM, no swap).
- **What's there:**
  - `/root/chibio` is a git checkout of fgp/ChiBio, initially on `master`.
    The legacy software runs from it through the `chibio` systemd service,
    whose unit is `/etc/systemd/system/chibio.service`.
  - Old data lives in `/root/chibio.old*`. **Never modify or delete it.**
- **Reactors:** two are connected (verified 2026-12-08): **M0**, device ID
  `49163623021729157794`, and **M2**, device ID `12296622731729157794`. More
  may be connected later.
- **⚠️ The hardware watchdog powers the reactors.** If nobody toggles P8_11
  (`gpio45`), the watchdog circuit cuts power to all reactors, and the I2C
  bus then jams: you get `ETIMEDOUT`/`EBUSY` and "timeout waiting for bus
  ready" in dmesg. With the legacy service stopped, **any hardware test must
  first toggle the watchdog** with the legacy timing (gpio45 high 50 ms, low
  150 ms, continuously) and wait about 2–3 s before touching I2C. Keep
  toggling for the whole test. When you stop toggling, the reactors lose
  power. That is a safe state: the PWM chips reset with all outputs off.
  - **GPIO:** `/sys/class/gpio/gpio45` is the watchdog, `gpio47` the
    multiplexer RESET (keep it high), and `gpio27` the D-latch (high). All are
    already exported as outputs.

### What you may do without asking
- **Run test code on the device,** including running the new binaries by hand.
  Put files under `/root/chibio`, e.g. binaries in `/root/chibio/bin/`, and
  use `/tmp` for scratch.
- **Use git in `/root/chibio`:** fetch, pull, switch branches and so on.
  Agent forwarding (`ssh -A chibio`) gives access to GitHub. Remember that
  `/root/chibio.old*` are not repositories, and must not be touched.
- **The legacy `chibio` service:** you may stop and start it
  (`systemctl stop|start|status chibio`). **Recommended: stop it at the
  beginning of your work** (`systemctl stop chibio`) and leave it stopped.
  It's the old code, doesn't need to run, and would only get in your way.
  - **It must not run while new code uses the I2C bus,** because two processes
    driving the multiplexer corrupt each other's transfers.
  - It is still *enabled*, so it starts again after a reboot. After a reboot,
    stop it again. Don't disable it without asking.
- **New chibio-related systemd services:**
  - you may create unit files for them, named `chibio-*.service`, in
    `/etc/systemd/system/` (where `chibio.service` lives);
  - you may run `systemctl daemon-reload` and start, stop and restart them;
  - make sure only one stack (legacy or new) drives the hardware at a time.

  Leave every other service alone.
- **Rebooting the device** is allowed, but **avoid it whenever possible.** If
  the device doesn't come back, nobody can fix it remotely, and your work stops
  there. Only reboot when nothing else helps, e.g. a wedged I2C bus or kernel
  driver that a service restart can't fix.
  - **Before rebooting,** stop the new stack so the heater and pumps are off,
    and make sure nothing important is left only in `/tmp`.
  - **After rebooting,** ssh usually works again after about 1 minute, but
    networking problems can make it take much longer. **Be patient:** keep
    retrying for **at least 30 minutes**, e.g. every 30 s at first and every
    few minutes later. Don't conclude it's dead early. Only if it is still
    unreachable after that, stop and report to the user.
  - **Once it's back:** the legacy `chibio` service starts again (it's still
    enabled), so stop it before running new code. The clock may be wrong until
    NTP syncs.
- **The system clock:** you may change it as needed for testing, e.g. to test
  the clock-trust and time-confirmation paths (REFACTORING.md §5.5), with
  `clock_settime`, `date -s`, or by stopping and starting
  `systemd-timesyncd`.
  - Restore a correct, NTP-synchronised clock afterwards: start
    `systemd-timesyncd` again if you stopped it, and check `timedatectl`.
  - Don't change the timesyncd configuration itself.
- **Actuation on M0:**
  - stirring may be turned on, within the legacy ranges above (level 0.5 in
    tests, with the legacy spin-up);
  - the heater may be turned on, **strictly following the HEATER SAFETY rules
    above** (≤ 1 s until regulation is proven, target ≤ 35 °C with the safety
    test profile, a hard cut-off in every heating test);
  - pumps may run, but **only for a few seconds at a time.** The tubing isn't
    connected to anything.
- **Local machine:** install Rust tooling and crates as needed (`cargo install`,
  `rustup target add`, dependencies).

### What needs the user's explicit permission, every time
- Any change outside `/root/chibio`, `/tmp` and the `chibio-*` unit files in
  `/etc/systemd/system/` on the device. That includes packages, other systemd
  units, the rest of `/etc`, users, network settings, system-wide pip,
  and disabling or enabling the legacy `chibio.service`. Ask, and don't
  invent workarounds to avoid asking. Each approval covers only that one
  change.

## Cross-compiling for the device
- **Target:** `armv7-unknown-linux-musleabihf` (static binaries), built with
  `cargo zigbuild --release --target armv7-unknown-linux-musleabihf`.
- **PATH:** `~/.cargo/bin` (which holds `cargo-zigbuild`) may not be on PATH.
  Use `PATH=$HOME/.cargo/bin:$PATH`.
- **zig is installed as a snap, and its library directory is read-only.**
  cargo-zigbuild fails with "Read-only file system" unless `ZIG_LIB_DIR`
  points to a writable copy of `/snap/zig/<rev>/lib` (~185 MB). Use the shared
  copy at `~/.cache/chibio/zig-lib`, and create it with
  `cp -r /snap/zig/current/lib ~/.cache/chibio/zig-lib` if it's missing.
- **Verified 2026-12-08:** a static armv7 binary with tarpc, tokio and Rhai
  runs on the device. A tarpc call over a Unix socket takes about 0.5 ms
  there.
