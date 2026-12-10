# Handover to another computer (2026-12-10)

Start Claude Code in the clone and say: *"Read docs/handover/HANDOVER.md
and continue."* The rules are in [CLAUDE.md](../../CLAUDE.md); device work
also needs the `deploy-and-run-on-device` skill.

## Where things stand

- `rust` and `master` are identical and hold all finished work. `legacy`
  holds the old software.
- The device was shut down cleanly on 2026-12-10 for the move to the lab.
- **The rejoin fix is merged:** a reactor now comes back by itself after a
  power loss, bus jam or long hang. It is tested on the simulator, not yet
  on the device.
- **Fault tests on the device:** `device-sim` passed 18 of 20
  ([report](../measurements/fault-campaign-device-sim-2026-12-10.md)); both
  failures are the rejoin bug. `device-h0` was stopped early and has no
  useful results.

## Next steps

1. Rerun `device-sim` (at least `sim-stop-hal-3000ms` and
   `sim-stop-hal-45000ms`) with the rejoin fix in.
2. Run `device-h0` from the start (heater off, roughly 4-6 h).
3. Build the heater set-ups for `device-h2` and `device-h1` into
   `crates/chibio-testkit/src/device_stack.rs`; they end in an error today.
   Both sets also require `hw-0` and `hw-0b` to pass, and the MODE1 checks
   of `hw-0b` are skipped today. Then run `device-h2`, then `device-h1`.
4. Write the campaign report to `docs/measurements/`.
5. Go through the findings below with the user.

Running a set (details: [DEVELOPMENT.md](../DEVELOPMENT.md),
[FAULT-TEST-PLAN.md](../FAULT-TEST-PLAN.md)):

```sh
deploy/fault-campaign.sh --set device-h0 --detach     # builds, deploys, prints a timestamp TS
deploy/fault-campaign.sh --status TS
deploy/fault-campaign.sh --collect TS --out DIR       # also stops it and cleans up
```

The legacy service starts whenever the device boots. Stop it first:
`ssh chibio systemctl stop chibio`.

The GitHub repository is now called ChiBioSquared; the device's checkout
still has the old address:
`ssh chibio git -C /root/chibio remote set-url origin git@github.com:fgp/ChiBioSquared.git`
(GitHub redirects the old one until then; check its current form with
`remote -v` first).

## Decisions by the user (2026-12-10)

- **Rejoin fix (implemented):** (1) a jam while the power is already cut is only logged;
  (2) a gap of more than 1.5 s in the watchdog toggling counts as a power
  loss; (3) re-initialisation after power returns also probes slots that
  were quarantined automatically; (4) a power cycle ordered while the power
  is already off counts as done; (5) no 10-minute wait and no manual-only
  re-admission. `docs/hal.md` 7.5 changes accordingly (signed off).
- **Scripts:** "failed" is diagnostic only; scripts stay active. A wedged
  script makes its process commit, then restart.
- **Thermostat:** a failed temperature read is a blind run, duty decaying.
- **Manual control:** no manual heater; manual UV stays allowed.
- **Dropped:** W1 (IR sensor reading wrong: checks would add new failure
  cases) and W7 (a crash loses up to a minute of changes: crashes are rare,
  and recovery matters for long experiments).
- **Fault tests:** real I2C faults only through `strace`, nothing compiled
  into the HAL, no guard process. `device-h2` is approved.

## Findings not yet decided or filed

- A full data directory raises no alert (W5).
- A pump runs 1-2 s long after a failed stop write; with a 1.5 s bus delay
  pump stops are 1-1.7 s late.
- Random stirrer write failures leave the stirrer on during a measurement.
- After a fault recovery the cycle sometimes measures twice under one cycle
  number (chaos seeds 17, 22, 31, 50). Pump 1 restarting at a stale rate
  has not been rechecked since the rejoin fix.
- A clean restart while pump 2 runs leaves the stirrer off for about 70 s.
- `od_calibration`: accepts a saturated or stuck zero; a permanent
  spectrometer failure never ends it; a restart resets its window.
- A stopped HAL or reactor process is replaced only after about 100 s (W6).
- No resume event after a reactor respawn.
- `c1` acts on FP1's default of 0 when FP1 is off (as legacy).
- In-process test rig: outputs can keep running after a device faulted; not
  checked on the real HAL.
- Random-fault sweep (seeds 11-60): 44 of 50 pass. Besides the four above,
  seed 51 fails on a cycle period of 170 s after an activation, and seed 38
  failed once with the stirrer on during a measurement.
- Timing-flaky under parallel load, pass alone: `b7_hang_4_s`,
  `chaos_seed_10`, `cu5_a_restart_during_a_dose…`.

## Setting up the new computer (Ubuntu 26.04)

Not yet tried on 26.04; the packages were checked to exist there. The old
computer has Ubuntu 24.04, Rust 1.100.1, cargo-zigbuild 0.24.1, zig 0.17.1.

**Rust and zigbuild**

```sh
sudo apt update
sudo apt install build-essential git rustup strace
rustup default stable
rustup target add armv7-unknown-linux-musleabihf
cargo install --locked cargo-zigbuild --version 0.24.1
sudo snap install zig --classic --beta
echo 'export PATH="$HOME/.cargo/bin:$PATH"' >> ~/.bashrc
```

zig must be the snap: `deploy/env.sh` copies its library to
`~/.cache/chibio/zig-lib` on first use. Only the beta channel has a release.
If `~/.cargo/bin` is missing from `PATH`, open a new terminal.

**The repository**

```sh
mkdir -p ~/Versioned && cd ~/Versioned
git clone git@github.com:fgp/ChiBioSquared.git && cd ChiBioSquared
git switch rust
cargo test -p chibio-api      # checks the Rust set-up
deploy/build.sh               # checks the cross-build for the device
```

**The device.** Copy the SSH key that logs in to it, and add to
`~/.ssh/config`:

```
Host chibio
    User root
    Hostname 10.42.0.85
```

The old computer reached it over an Ethernet adapter whose connection is
shared (IPv4 "Shared to other computers", own address 10.42.0.1). To
recreate that, with the adapter's name from `ip -br link`:

```sh
sudo nmcli connection add type ethernet ifname <adapter> con-name "Chi.Bio USB-Ethernet" ipv4.method shared
```

If the device gets another address there, `ip neigh` shows it. On another
network, change `Hostname` (and the 10.42.0.85 in the skill).

**Claude's saved notes** are in [claude-memory/](claude-memory/). Copy them
into Claude's folder for this project, which is named after the clone's path
with `/` replaced by `-`. From the clone's top folder:

```sh
d=~/.claude/projects/$(pwd | tr / -)/memory; mkdir -p "$d"; cp docs/handover/claude-memory/*.md "$d"/
```
