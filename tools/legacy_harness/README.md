# Legacy harness (WP 0.2)

Runs the **unmodified** legacy `app.py` (repo root, Python 3, BeagleBone code)
on a development machine against a register-level model of the reactors, and
exports JSON fixtures for the Rust port:

* `tests/fixtures/golden/*.json` - exact I2C/GPIO transaction sequences,
* `tests/fixtures/vectors/*.json` - characterisation vectors for
  `RegulateOD`, `Zigzag` and the `Thermostat` control math.

Formats are described in `tests/fixtures/README.md`. This file describes the tool.

**No hardware is touched.** Nothing here opens `/dev/i2c-*`, a GPIO or the network.

## Setup and use

```sh
tools/legacy_harness/setup_venv.sh          # creates .venv (gitignored): flask, numpy, simplejson
python3 tools/legacy_harness/export.py          # regenerate every fixture (re-execs inside .venv)
python3 tools/legacy_harness/export.py --check  # exit 1 if committed fixtures differ from a fresh run
```

The export is deterministic (no wall-clock time, seeded `random.Random`, virtual
clock); two runs produce byte-identical files. The last `app.py` commit hash is
written into each fixture (`legacy_source.last_commit`).

## How `app.py` is loaded (`harness.py`)

`Harness` is a context manager. On entry it

1. injects fake modules into `sys.modules`: `Adafruit_GPIO` / `Adafruit_GPIO.I2C`,
   `Adafruit_BBIO` / `Adafruit_BBIO.GPIO`, `smbus2`, and an empty `serial`;
2. replaces `time.sleep` by a virtual clock (nothing sleeps; sleeps >= 10 ms are
   recorded as `sleep` ops), and `os._exit` by an exception `LegacyExit(code)`;
3. temporarily replaces `threading.Thread` by `StubThread` while importing, so
   `app.Thread` is the stub. `start()` never starts a thread; it records the
   target name in `Harness.threads` and only runs the target synchronously while
   `Harness.thread_budget > 0` (used to execute exactly one pass of the
   self-respawning `PumpModulation`). The watchdog chain therefore never runs
   (and `sysItems['Watchdog']['ON']` is also set to 0);
4. loads `app.py` by path as module `legacy_app` (fresh copy for every harness,
   so scenarios never share state) and swaps `app.datetime` for a subclass whose
   `now()` follows the virtual clock.

**`app.py` calls `initialiseAll()` at import time** (the `else:` of its
`__main__` guard), so reactors passed to `Harness(...)` are already initialised
when the context is entered; that start-up trace is `Harness.import_trace`. Use
`Harness({})` + `add_reactor(slot)` to plug a reactor in after import.
Legacy `print` output is captured (`Harness.legacy_output()`).

Files: `fakes.py` (bus + chip models + fake modules), `harness.py`, `golden.py`
(trace scenarios), `vectors.py` (control-algorithm vectors), `jsonout.py`
(compact deterministic JSON writer), `export.py`.

## Hardware model (`fakes.py`)

`Bus` implements the TCA9548 at 0x74: `write8(0x00, mask)` sets the channel
mask, `readRaw8` returns it. Chip operations resolve through the mask: exactly
one bit set and a reactor present in that slot, else `IOError` (so unpopulated
channels behave like absent devices and presence detection works). Per reactor
(`ReactorModel`, configured by `ReactorConfig`):

| Addr | Chip | Model |
|---|---|---|
| 0x18 / 0x1b | MCP9808 | reg 0x05 = alert flags + 13-bit temperature, MSB first; limits at 0 degC so any T>0 has flags 15 and 14 set (25 degC = 0xC190). Also 0x01, 0x06, 0x07. |
| 0x5a | MLX90614 (SMBus) | reg 0x07 = (T+273.15)/0.02; regs 0x3C-0x3F = configurable ID words; optional raw override (glitch). |
| 0x39 | AS7341 | stores written regs; SMUX RAM 0x00-0x13; reads 0x94 (status, 0x01) and 0x95-0xA0 (ADC0-5 low/high). Counts are *modelled*: the SMUX nibbles written by legacy select which photodiode channels feed each ADC; each channel's signal = ambient + sum(LED duty x response) (+ laser DAC), scaled by `(ISteps+1)/256 x gain_mult` (gain reg 0xAA: 0 -> 0.5x else 2^(g-1)), clamped to 65535. Only the register sequence is faithful; counts are plausible, not physical. |
| 0x48 | DAC | records every (reg, value) write pair; `last_word`. |
| 0x60 / 0x61 | PCA9685 | register file with power-on defaults; returns written values on read (legacy reads back); PRESCALE only writable while MODE1.SLEEP; ALL_LED_* (0xFA-0xFD) broadcast to all channels. |

LED-version detection: V1 hardware responds to LEDG (white, PWM ONL 0x12) on
nm583, V2 to LEDH (0x26); `ReactorConfig.led_version` / `led_response` choose.

`Word reads`: `Device.readU16(reg, little_endian)` follows Adafruit_GPIO 1.0.3
exactly: the kernel SMBus word is first-byte-in-low-byte; `little_endian=False`
(legacy passes `0`) swaps it back. The `read16` record carries `le`.

Fault injection: `Bus.inject(action, count, value, op=, addr=, reg=, slot=)` with
action `raise` (IOError), `override` (reads return `value`), `drop` (write
ignored); `Pca9685.drop_writes[reg] = n` ignores `n` register writes.

## Trace recorder

Every operation appends a record; schema in `tests/fixtures/README.md`
(`op`, `addr`, `reg`, `value`, `slot`, plus `le`, `err`, `kind`, `pin`).
Reads record the returned value, writes the written value (masked as the
Adafruit library does: `& 0xFF`). Failed operations carry `"err": true`.

## Decisions

* Branch is `rust-wp-0.2-legacy-harness`, not `rust/wp-0.2-legacy-harness`: git
  cannot hold `rust/...` while the branch `rust` exists.
* Bus settle sleeps (0.0005 s per I2CCom) are advanced in virtual time but not
  recorded (threshold 10 ms) to keep traces readable.
* Heavily repetitive full traces are only stored where they carry information:
  LED-version variants store the readings and outcome only (same register
  sequence as the base case).
* Control vectors are self-contained per step (full input + full output), so a
  port can test them statelessly. Simulated set points never exceed 37 degC.
