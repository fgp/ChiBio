# Debugging on the device

## Tracing the I2C bus

[`bus-trace.sh`](bus-trace.sh) records everything that happens on the
reactors' I2C bus and streams it to your computer, compressed:

```sh
docs/debugging/bus-trace.sh ~/.cache/chibio/bus-traces/$(date +%Y%m%d-%H%M%S).gz
```

It runs until Ctrl-C. Start it before the test or problem to be examined; it
can also be attached to a running stack. `CHIBIO_HOST` overrides the host
(`chibio`).

It uses only the kernel's own tracing (ftrace tracepoints and kernel probes),
so the HAL needs no instrumentation. It sees what actually reached the driver,
including transfers of other programs. Nothing is written to the device's
disk. The trace buffer (4 MB) bridges short network stalls; events that
do not fit are lost, which the trace reports as `LOST n EVENTS`. When the
script ends it removes its probes again. If it was killed the hard way and the
next run says "already running", remove what is left with a reboot, or:

```sh
ssh chibio 'cd /sys/kernel/debug/tracing; echo 0 > instances/chibio/events/enable; rmdir instances/chibio; grep -o "chibio/[a-z_]*" kprobe_events | while read p; do echo "-:$p" >> kprobe_events; done'
```

### Reading a trace

```sh
zcat TRACE.gz | less
```

Each line holds the thread (the HAL's slot executors are called
`hal-exec-M0`, its watchdog thread `hal-watchdog`), the time in seconds since boot
(monotonic clock) and the event:

| Event | Meaning |
|---|---|
| `smbus_write`, `smbus_read` | a transfer starts: `a=` address, `c=` register, data in `[...]` |
| `smbus_reply` | the data read |
| `smbus_result` | `res=0`, or the error: -110 `ETIMEDOUT`, -16 `EBUSY`, -121 `EREMOTEIO` (no acknowledge) |
| `cb_wait_ret` | `ret=-110`: the driver waited for the bus to be free, but it stayed busy (failures only) |
| `cb_xfer_ret` | a raw transfer failed in the driver (failures only) |
| `cb_reset`, `cb_init` | the driver reset or re-initialised the I2C controller (`cb_init` also happens on every wake-up from idle) |
| `cb_recover`, `cb_recover_ret` | the driver's own bus recovery |
| `cb_scl`, `cb_sda` | the line levels the recovery saw: 0 = something holds the line low |
| `gpio_value: 45`, `47`, `27` | the HAL wrote the watchdog, multiplexer RESET or D-latch pin |
| `console` | a kernel message |
| `signal_generate` | a signal was sent to a chibio process: 19 stop, 18 continue, 15 terminate, 9 kill |
| `tracing_mark_write: wall` | the UTC time at this point, to match the logs |

Address `0x74` is the multiplexer; the others are in [hal.md](../hal.md),
section 1.2. A normal operation looks like: select the slot (write to
`0x74`), read it back, the transfers, deselect (write 0 to `0x74`).

Useful starting points:

```sh
zcat TRACE.gz | grep -n 'signal_generate\|cb_recover\|cb_reset\|console\|cb_s[cd]'   # what went wrong when
zcat TRACE.gz | grep -n -m1 'smbus_result.*res=-1[16]'                               # the first failure
```
