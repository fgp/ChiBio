# Legacy fixtures

Generated from the unmodified legacy `app.py` by
`tools/legacy_harness/`, both on the branch `legacy_harness`.
**Do not edit by hand.** Regenerate there with

```sh
tools/legacy_harness/setup_venv.sh                 # once
python3 tools/legacy_harness/export.py             # rewrite all files
python3 tools/legacy_harness/export.py --check     # verify they are up to date
```

Output is deterministic. Every file has `schema`, `legacy_source`
(`file`, `last_commit` of `app.py`) and a short `description`.

## golden/*.json: I2C / GPIO traces (`chibio-legacy-golden/1`)

```
{ "schema", "fixture", "description", "legacy_source", "cases": [ case, ... ] }
case = {
  "name", "description",
  "setup":   what state / hardware configuration the case starts from,
  "call":    the legacy call, as text,
  "returns": values the legacy code produced (decoded temperature, ADC counts,
             DeviceID, LED version, exit_code if os._exit was hit, ...),
  "trace":   [ record, ... ]  (null where omitted, see "description"),
  "registers_after": PCA9685 registers (0x60 / 0x61) that differ from power-on
             defaults + every DAC write pair, hex-string keys,
  "threads_started": names of Thread targets the legacy code started (not run,
             except where noted: pumps run one pass),
  "trace_truncated": {"recorded_length", "kept"}   (only when shortened)
}
```

Each case runs on a freshly imported and fully initialised legacy app (unless
the case says otherwise); the trace starts at the call. Cases list the
(unrecorded) preconditions in `setup`.

### Record schema

Every record has `op`, `addr`, `reg`, `value`, `slot`; some have extras.

| `op` | meaning | `addr` | `reg` | `value` | extras |
|---|---|---|---|---|---|
| `mux_write` | `write8(0x00, mask)` on the TCA9548 | 116 (0x74) | 0 | mask written | |
| `mux_read` | `readRaw8()` of the multiplexer | 116 | null | mask returned | |
| `write8` | `Device.write8(reg, v)` | device | register | value written (& 0xFF) | |
| `read8` | `Device.readU8(reg)` | device | register | value returned | |
| `write16` | `Device.write16(reg, v)` | device | register | value (& 0xFFFF) | |
| `read16` | `Device.readU16(reg, little_endian)` | device | register | value returned (after the library's byte swap) | `le`: bool |
| `smbus_read_word` | `SMBus.read_word_data(addr, reg)` | 0x5a | register | raw SMBus word (first wire byte in the low byte) | |
| `gpio` | `GPIO.setup` / `GPIO.output` | null | null | `"OUT"` for setup, else 0/1 | `kind`: `setup`/`output`, `pin` (`"P8_15"`) |
| `sleep` | `time.sleep(s)` (only >= 10 ms) | null | null | seconds | |

* `slot` is `"M0".."M7"` for device operations (derived from the multiplexer
  mask at the time), null for multiplexer, GPIO and sleep records.
* A failed operation (IOError) has `"err": true`; `value` is the attempted
  write value or null for reads.
* All numbers are integers in decimal (addresses: 116 = 0x74, 24 = 0x18,
  27 = 0x1b, 90 = 0x5a, 57 = 0x39, 72 = 0x48, 96 = 0x60, 97 = 0x61).
* Each legacy `I2CCom` produces: `mux_write(mask)`, `mux_read`, the device op,
  `mux_write(0)`. A multiplexer failure/retry shows as extra records plus
  `sleep 0.02` (see `bus_faults.json`).

### Files

| File | Contents |
|---|---|
| `init.json` | full start-up (`initialiseAll`, includes GPIO setup, 2 s wait, presence probe of all 8 slots, GetID, turnEverythingOff, LED-version detection) for one V1 reactor; `initialise('M0')` for a cold reactor; absent slot; LED-version variants V2 / unknown / both (readings and outcome only) |
| `turn_off.json` | `turnEverythingOff` |
| `scan.json` | `scanDevices('all')`/one slot with M0+M3 populated, `GetID` incl. ambiguous short words |
| `set_pwm.json` | every PWM output through `SetOutput`: LEDA-LEDI, LEDB/LEDI mixing with LEDV, LEDV, UV, Heat, Stir (0.3/0.5/0.9/1.0/off with the spin-up sleeps), Pump1-4 (one `PumpModulation` pass), direct `setPWM` on 0x60 and 0x61, first-use start-up, read-back retry and fatal read-back failure |
| `laser.json` | `SetOutput('M0','LASER650')` at 0, 0.1, 0.5, 1.0 and off: DAC write pair |
| `as7341.json` | `GetLight` for 1/5/6-channel sets with several gains and integration steps, clamping, `OFF`, `AS7341Read(reset=1)`, `GetSpectrum`, `GetTransmission`, read failure retry / "unity values" |
| `temperature.json` | `MeasureTemp` Internal / External / IR; decoded values; IR 1000 degC glitch guard |
| `bus_faults.json` | multiplexer readback mismatch, multiplexer write failures (watchdog + reset pin), device read retries |

**AS7341 counts are modelled** (see `tools/legacy_harness/README.md` on that branch), not
measured: compare register sequences, and decoded results only for the
counts the model returned (stored in the case).

## vectors/*.json: control algorithm vectors (`chibio-legacy-vectors/1`)

```
{ "schema", "function", "description", "legacy_source",
  "input_fields": {...defaults and notes...}, "output_fields": [...],
  "cases": [ { "name", "description", "carried": bool,
               "steps": [ { "input": {...}, "output": {...} }, ... ] } ] }
```

* Keys are dotted paths into `sysData['M0']`, e.g. `"OD.current"`,
  `"Pump1.record"`; `input_fields.defaults` lists every input key. An
  `input` always contains **all** keys of the function (steps are
  self-contained: apply `input`, run the function, compare `output`).
* Record lists are *tails*: `OD.record` last 1, `time.record` last 2,
  `Pump1.record` last 10 - the only elements the function can read. Their
  *length* matters where the legacy code checks it (`len(time.record) < 2`;
  `cycles>15` needs >= 10 Pump1 records, else `IndexError`).
* `output` holds the state fields the function writes plus
  `set_output_calls` (`SetOutput(M,item)` calls in order, each with the
  item's `ON` and `target` at that moment; no hardware is driven),
  `terminal` (messages passed to `addTerminal`), and `exception`
  (`null` or `{"type","message"}`; legacy exceptions are part of the
  behaviour; fields written before the exception are still reported).
* `carried: true` cases chain steps like the live system: the next `input`
  is the previous `output` plus the new measurement and the record
  bookkeeping that `runExperiment` does *after* `RegulateOD`.
* Floats are Python `repr`, i.e. exact double values; compare with exact
  equality or a few ulps (legacy is plain f64 arithmetic).

| File | Function | Highlights |
|---|---|---|
| `regulate_od.json` | `RegulateOD` | cycles<3, missing time points, P term + 0.02 clamp, both integrators (reset / accumulate / frozen), noise guard, OD target <= 0, zero/negative dt, volume 0, chemostat, directions, `cycles%5==1` flush, `pastpumping` check after cycle 15 (incl. `range(-10,-1)` quirk, short record `IndexError`), Zigzag via RegulateOD, 3 carried sequences |
| `regulate_od_random.json` | `RegulateOD` | 6 seeded closed-loop plants (plain, outliers/zero OD, chemostat window, zigzag, direction flips, idle/pump-off) = 300 steps |
| `zigzag.json` | `Zigzag` | band switching with hysteresis, empty record, growth-rate estimator conditions, 2 seeded plants (200 steps) |
| `thermostat.json` | `Thermostat(M,'Thermostat')` | P / PI branches, `last=-1` reset, set-point jump reset, I clamps, U clamps and Heat.ON, MPC term variants, cycle times, OFF at entry, stop/supersede during sleep, 4 carried plants. `ir_measurement` is what `MeasureTemp(M,'IR')` stores; `sleeps_s` is the `time.sleep(dt)`; `respawned` whether a new Thermostat thread would be started |

## Legacy behaviour worth knowing (verified by these fixtures)

* `import app` runs `initialiseAll()` (hardware access at import time).
* MCP9808 decode `float(int(bin(raw)[6:],2))/16` only works because the
  chip's alert flags 15/14 are set for T > 0 degC (limits at power-up value);
  negative temperatures decode to garbage (-5.25 -> 58.75).
* The AS7341 SMUX writes skip RAM address 0x13 (and 0x09): the NIR and
  FLICKER channels are never routed, so `NIR` always reads 0.
* After an AS7341 read error `I2CCom` returns -1 (no retry), the decode
  raises `ValueError` (`bin(-1)`), and `GetLight` retries once with
  `reset=1`, then falls back to ADC0=1, others 0.
* `pastpumping` sums `Pump1.record[-10..-2]`: the most recent record is
  excluded. With `cycles>15` and a 5-9 entry record it raises `IndexError`.
* Thermostat's first iteration always resets the integrator
  (`Thermostat.last=-1` sentinel); `else` branch at the end is unreachable
  without a concurrent thread; `U==0.0` leaves `Heat.ON=1`.
* The legacy `GetID` concatenates the four SMBus words as unpadded decimals
  (ambiguous, but this is the device ID format).
